use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{QoderProvider, resolve_config_dir};
use crate::models::{MessageRole, Provider};
use crate::provider::SessionProvider;

pub(super) const SESSION_ID: &str = "11111111-1111-4111-a111-111111111111";
pub(super) const CHILD_AGENT_ID: &str = "aaaaaaaaaaaaaaaaa";

fn write_project_session(
    projects_root: &Path,
    slug: &str,
    session_id: &str,
    lines: &[String],
) -> PathBuf {
    let project_dir = projects_root.join(slug);
    fs::create_dir_all(&project_dir).unwrap();
    let path = project_dir.join(format!("{session_id}.jsonl"));
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    path
}

/// Minimal Qoder wire: workspace-directories, runtime-config, one user turn,
/// one assistant turn with thinking/text/tool_use/usage, merged tool result.
pub(super) fn sample_root_lines() -> Vec<String> {
    vec![
        format!(
            r#"{{"type":"workspace-directories","sessionId":"{SESSION_ID}","directories":["/tmp/demo-project"]}}"#
        ),
        format!(
            r#"{{"type":"runtime-config","sessionId":"{SESSION_ID}","model":"qmodel-example","reasoningEffort":null,"contextWindow":200000,"generation":null,"timestamp":1700000000000}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"u1","timestamp":"2026-06-01T10:00:00.000Z","message":{{"role":"user","content":[{{"type":"text","text":"Hello Qoder"}}]}},"isSidechain":false,"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}","userType":"external","entrypoint":"cli","version":"1.1.0-example","gitBranch":"main"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","timestamp":"2026-06-01T10:00:01.000Z","message":{{"id":"msg-1","type":"message","role":"assistant","model":"qmodel-example","stop_reason":null,"content":[{{"type":"thinking","thinking":"plan it"}},{{"type":"text","text":"Running a command."}},{{"type":"tool_use","id":"call_1","name":"Bash","input":{{"command":"ls"}}}}],"usage":{{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"credits":0.5,"billable":true}}}},"isSidechain":false,"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}","version":"1.1.0-example"}}"#
        ),
        format!(
            r#"{{"type":"user","uuid":"r1","timestamp":"2026-06-01T10:00:02.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"call_1","content":"file.txt"}}]}},"toolUseResult":{{"kind":"completed","stdout":"file.txt","stderr":"","exitCode":0,"interrupted":false,"isImage":false}},"sourceToolAssistantUUID":"a1","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}","version":"1.1.0-example"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a2","timestamp":"2026-06-01T10:00:03.000Z","message":{{"id":"msg-2","type":"message","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"Done."}}]}},"isSidechain":false,"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}","version":"1.1.0-example"}}"#
        ),
    ]
}

#[test]
fn resolve_config_dir_prefers_explicit_root_then_cli_home_then_user_home() {
    assert_eq!(
        resolve_config_dir(
            Some(OsString::from("/custom/qoder")),
            Some(OsString::from("/cli-home")),
            Some(PathBuf::from("/home/user")),
        ),
        Some(PathBuf::from("/custom/qoder"))
    );
    assert_eq!(
        resolve_config_dir(
            Some(OsString::new()),
            Some(OsString::from("/cli-home")),
            Some(PathBuf::from("/home/user")),
        ),
        Some(PathBuf::from("/cli-home/.qoder"))
    );
    assert_eq!(
        resolve_config_dir(None, None, Some(PathBuf::from("/home/user"))),
        Some(PathBuf::from("/home/user/.qoder"))
    );
    assert_eq!(resolve_config_dir(None, None, None), None);
}

#[test]
fn scan_all_discovers_root_and_subagent_transcripts_and_ignores_sidecars() {
    let dir = TempDir::new().unwrap();
    let projects = dir.path().join("projects");
    let root_lines = sample_root_lines();
    write_project_session(&projects, "-tmp-demo-project", SESSION_ID, &root_lines);

    // Sidecars that must never be indexed as sessions.
    let session_dir = projects.join("-tmp-demo-project").join(SESSION_ID);
    fs::create_dir_all(session_dir.join("compression-v2")).unwrap();
    fs::write(session_dir.join("state.json"), r#"{"sessionId":"opaque"}"#).unwrap();
    fs::write(session_dir.join("compression-v2").join("state.json"), "{}").unwrap();

    // A delegated child transcript with its meta sidecar and a task file.
    let subagents = session_dir.join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    let child_lines = [
        format!(
            r#"{{"type":"user","uuid":"cu1","timestamp":"2026-06-01T10:00:10.000Z","message":{{"role":"user","content":"Look around"}},"isSidechain":true,"agentId":"{CHILD_AGENT_ID}","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}","version":"1.1.0-example"}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"ca1","timestamp":"2026-06-01T10:00:11.000Z","message":{{"id":"child-msg-1","role":"assistant","model":"qmodel-example","content":[{{"type":"text","text":"Found it."}}]}},"isSidechain":true,"agentId":"{CHILD_AGENT_ID}","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}","version":"1.1.0-example"}}"#
        ),
    ];
    fs::write(
        subagents.join(format!("agent-{CHILD_AGENT_ID}.jsonl")),
        child_lines.join("\n") + "\n",
    )
    .unwrap();
    fs::write(
        subagents.join(format!("agent-{CHILD_AGENT_ID}.meta.json")),
        r#"{"agentType":"Explore","toolUseId":"call_agent_1","description":"Inspect repo","invocationName":"Explore"}"#,
    )
    .unwrap();
    fs::write(subagents.join("task-abc123.json"), r#"{"taskId":"abc123"}"#).unwrap();

    let provider = QoderProvider::with_projects_dir(projects.clone());
    let sessions = provider.scan_all().unwrap();
    let ids: Vec<&str> = sessions.iter().map(|s| s.meta.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "expected root + child only, got {ids:?}");
    assert!(ids.contains(&SESSION_ID));
    assert!(ids.contains(&format!("agent-{CHILD_AGENT_ID}").as_str()));
    for session in &sessions {
        assert_eq!(session.meta.provider, Provider::Qoder);
        assert_eq!(session.meta.model.as_deref(), Some("qmodel-example"));
        assert_eq!(session.meta.cc_version.as_deref(), Some("1.1.0-example"));
    }

    let root = sessions.iter().find(|s| s.meta.id == SESSION_ID).unwrap();
    assert_eq!(root.meta.project_path, "/tmp/demo-project");
    assert_eq!(root.meta.project_name, "demo-project");
    assert_eq!(root.meta.title, "Hello Qoder");
    assert_eq!(root.meta.git_branch.as_deref(), Some("main"));
    assert!(!root.meta.is_sidechain);
    assert_eq!(root.meta.message_count, root.messages.len() as u32);
    assert!(root.meta.created_at > 0 && root.meta.updated_at >= root.meta.created_at);

    let roles: Vec<MessageRole> = root.messages.iter().map(|m| m.role.clone()).collect();
    assert_eq!(
        roles,
        vec![
            MessageRole::User,
            MessageRole::System,
            MessageRole::Assistant,
            MessageRole::Tool,
            MessageRole::Assistant,
        ]
    );
    assert_eq!(root.messages[1].content, "[thinking]\nplan it");
    let bash = &root.messages[3];
    assert_eq!(bash.tool_name.as_deref(), Some("Bash"));
    assert_eq!(bash.content, "file.txt");
    let metadata = bash.tool_metadata.as_ref().unwrap();
    assert_eq!(metadata.raw_name, "Bash");
    assert_eq!(
        metadata.ids.get("tool_use_id").map(String::as_str),
        Some("call_1")
    );
    assert_eq!(
        metadata.ids.get("assistant_id").map(String::as_str),
        Some("a1")
    );

    assert!(bash.token_usage.is_none());
    assert_eq!(root.usage_events.len(), 1);
    assert_eq!(root.meta.input_tokens, 0, "totals fill at index time");
    assert_eq!(root.meta.output_tokens, 0);
}

#[test]
fn subagent_child_links_parent_and_uses_meta_description_title() {
    let dir = TempDir::new().unwrap();
    let projects = dir.path().join("projects");
    write_project_session(
        &projects,
        "-tmp-demo-project",
        SESSION_ID,
        &sample_root_lines(),
    );
    let subagents = projects
        .join("-tmp-demo-project")
        .join(SESSION_ID)
        .join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    fs::write(
        subagents.join(format!("agent-{CHILD_AGENT_ID}.jsonl")),
        format!(
            r#"{{"type":"user","uuid":"cu1","timestamp":"2026-06-01T10:00:10.000Z","message":{{"role":"user","content":"Look around"}},"isSidechain":true,"agentId":"{CHILD_AGENT_ID}","cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
        ) + "\n",
    )
    .unwrap();
    fs::write(
        subagents.join(format!("agent-{CHILD_AGENT_ID}.meta.json")),
        r#"{"agentType":"Explore","description":"Inspect repo"}"#,
    )
    .unwrap();

    let provider = QoderProvider::with_projects_dir(projects);
    let sessions = provider.scan_all().unwrap();
    let child = sessions
        .iter()
        .find(|s| s.meta.id == format!("agent-{CHILD_AGENT_ID}"))
        .expect("child session must be discovered");
    assert_eq!(child.meta.parent_id.as_deref(), Some(SESSION_ID));
    assert!(child.meta.is_sidechain);
    assert_eq!(child.meta.title, "Inspect repo");
    assert_eq!(child.meta.project_path, "/tmp/demo-project");

    let sidecar = subagents.join(format!("agent-{CHILD_AGENT_ID}.meta.json"));
    let mut known = known_sources(&sessions);
    assert!(provider.scan_incremental(&known).unwrap().parsed.is_empty());
    fs::write(
        &sidecar,
        r#"{"agentType":"Explore","description":"Review files"}"#,
    )
    .unwrap();
    let changed = provider.scan_incremental(&known).unwrap();
    assert_eq!(changed.parsed.len(), 1);
    assert_eq!(changed.parsed[0].meta.title, "Review files");
    known.extend(known_sources(&changed.parsed));
    fs::rename(&sidecar, sidecar.with_extension("bak")).unwrap();
    let missing = provider.scan_incremental(&known).unwrap();
    assert_eq!(missing.parsed[0].meta.title, "Look around");
    known.extend(known_sources(&missing.parsed));
    fs::write(sidecar, r#"{"agentType":"Explore"}"#).unwrap();
    let added = provider.scan_incremental(&known).unwrap();
    assert_eq!(added.parsed[0].meta.title, "Explore");
}

fn known_sources(
    sessions: &[crate::provider::ParsedSession],
) -> std::collections::HashMap<String, crate::provider::SourceState> {
    sessions
        .iter()
        .map(|s| {
            (
                s.meta.source_path.clone(),
                crate::provider::SourceState {
                    size: s.meta.file_size_bytes,
                    mtime: s.source_mtime,
                    title: None,
                    session_ids: vec![s.meta.id.clone()],
                },
            )
        })
        .collect()
}

#[test]
fn desktop_title_tracks_only_its_session_and_home_without_editing_the_transcript() {
    for layout in ["Library/Application Support", "AppData/Roaming"] {
        check_desktop_task(layout);
    }
}

fn check_desktop_task(layout: &str) {
    let home = TempDir::new().unwrap();
    let projects = home.path().join(".qoder/projects");
    write_project_session(
        &projects,
        "-tmp-demo-project",
        SESSION_ID,
        &sample_root_lines(),
    );
    let provider = QoderProvider::for_home(home.path());
    let original = provider.scan_all().unwrap();
    let mut known = known_sources(&original);
    let app = home.path().join(layout).join("com.qoder.app.stable");
    fs::create_dir_all(&app).unwrap();
    let db = rusqlite::Connection::open(app.join("main.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE chat_sessions (session_id TEXT PRIMARY KEY, title TEXT, deleted_at INTEGER);
         INSERT INTO chat_sessions VALUES ('other', 'Other task', NULL);",
    )
    .unwrap();
    assert!(provider.scan_incremental(&known).unwrap().parsed.is_empty());
    let config = projects.parent().unwrap();
    assert!(!super::desktop::has_task(config, SESSION_ID).unwrap());
    for title in ["任务一", "任务二", "   "] {
        db.execute(
            "INSERT OR REPLACE INTO chat_sessions VALUES (?1, ?2, NULL)",
            [SESSION_ID, title],
        )
        .unwrap();
        let changed = provider.scan_incremental(&known).unwrap().parsed;
        assert_eq!(changed.len(), 1);
        assert!(super::desktop::has_task(config, SESSION_ID).unwrap());
        let expected = if title.trim().is_empty() {
            "Hello Qoder"
        } else {
            title
        };
        assert_eq!(changed[0].meta.title, expected);
        assert_eq!(
            changed[0].messages[0].content,
            original[0].messages[0].content
        );
        known = known_sources(&changed);
        assert!(provider.scan_incremental(&known).unwrap().parsed.is_empty());
    }
    db.execute(
        "UPDATE chat_sessions SET deleted_at=1 WHERE session_id=?1",
        [SESSION_ID],
    )
    .unwrap();
    assert!(!super::desktop::has_task(config, SESSION_ID).unwrap());
    assert!(!super::desktop::has_task(&home.path().join("cli"), "other").unwrap());
}

#[test]
fn scan_incremental_reparses_only_appended_transcripts() {
    let dir = TempDir::new().unwrap();
    let projects = dir.path().join("projects");
    let root_path = write_project_session(
        &projects,
        "-tmp-demo-project",
        SESSION_ID,
        &sample_root_lines(),
    );
    let provider = QoderProvider::with_projects_dir(projects);

    let first = provider.scan_incremental(&Default::default()).unwrap();
    assert_eq!(first.parsed.len(), 1);
    let known = known_sources(&first.parsed);
    let unchanged = provider.scan_incremental(&known).unwrap();
    assert!(unchanged.parsed.is_empty());
    assert_eq!(unchanged.unchanged_source_paths.len(), 1);

    // Appending a transcript record changes the (size, mtime) fingerprint.
    let extra = format!(
        r#"{{"type":"user","uuid":"u9","timestamp":"2026-06-01T10:00:09.000Z","message":{{"role":"user","content":[{{"type":"text","text":"one more question"}}]}},"cwd":"/tmp/demo-project","sessionId":"{SESSION_ID}"}}"#
    );
    let mut content = fs::read_to_string(&root_path).unwrap();
    content.push_str(&extra);
    content.push('\n');
    fs::write(&root_path, content).unwrap();

    let reparsed = provider.scan_incremental(&known).unwrap();
    assert_eq!(reparsed.parsed.len(), 1);
    assert!(reparsed.unchanged_source_paths.is_empty());
    assert!(
        reparsed.parsed[0]
            .messages
            .iter()
            .any(|m| m.content == "one more question")
    );
}

#[test]
fn load_messages_rejects_mismatched_or_missing_sources() {
    let dir = TempDir::new().unwrap();
    let projects = dir.path().join("projects");
    let root_path = write_project_session(
        &projects,
        "-tmp-demo-project",
        SESSION_ID,
        &sample_root_lines(),
    );
    let provider = QoderProvider::with_projects_dir(projects);

    let loaded = provider
        .load_messages(SESSION_ID, root_path.to_str().unwrap())
        .expect("load")
        .messages;
    assert!(!loaded.is_empty());

    let mismatch = provider
        .load_messages(
            "22222222-2222-4222-a222-222222222222",
            root_path.to_str().unwrap(),
        )
        .expect_err("mismatched id must fail");
    assert!(mismatch.to_string().contains("does not contain session"));

    let missing = provider
        .load_messages(SESSION_ID, dir.path().join("gone.jsonl").to_str().unwrap())
        .expect_err("missing source must fail");
    assert!(
        missing
            .to_string()
            .contains("failed to parse Qoder session file")
    );
}

#[test]
fn resume_uses_the_profile_of_the_indexed_project() {
    let primary = dirs::home_dir().unwrap().join(".qoder");
    let path = primary.join("projects/work/task.jsonl");
    let config = super::config_for_source(&path).unwrap();
    assert_eq!(
        super::cli_command("task", config).unwrap(),
        "qoder --resume task"
    );
    assert!(super::config_for_source(Path::new("/other/task.jsonl")).is_none());
    #[cfg(not(windows))]
    assert_eq!(
        super::cli_command("task", Path::new("/tmp/other user's/.qoder")).unwrap(),
        r"qoder --config-dir '/tmp/other user'\''s/.qoder' --resume task"
    );
    assert_eq!(
        super::windows_config_arg(r"C:\用户\Work Tree\.qoder").unwrap(),
        r#""C:\用户\Work Tree\.qoder""#
    );
    for invalid in [r"C:\%TMP%", r"C:\$(Get-Date)", "line\nbreak", "bad\"path"] {
        assert!(super::windows_config_arg(invalid).is_err());
    }
}
