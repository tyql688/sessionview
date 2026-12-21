pub(crate) mod images;
pub mod parser;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::models::Provider;
use crate::provider::util::subagents_ancestor;
use crate::provider::{
    LoadedSession, ParsedSession, ProviderError, ScanOutcome, SessionProvider, SourceState,
};

pub(crate) struct Descriptor;
impl crate::provider::ProviderDescriptor for Descriptor {
    fn resume_command(&self, session_id: &str, _variant_name: Option<&str>) -> Option<String> {
        Some(format!("claude --resume {session_id}"))
    }
    fn display_key(&self, _variant_name: Option<&str>) -> String {
        "claude".into()
    }
    fn sort_order(&self) -> u32 {
        0
    }
    fn color(&self) -> &'static str {
        "#d97757"
    }
    fn cli_command(&self) -> &'static str {
        "claude"
    }
    fn parser_revision(&self) -> Option<&'static str> {
        Some("4")
    }
}

pub struct ClaudeProvider {
    home_dir: PathBuf,
}

impl ClaudeProvider {
    pub fn new() -> Option<Self> {
        let home_dir = dirs::home_dir()?;
        Some(Self { home_dir })
    }

    /// Test constructor: point the provider at a fake home directory.
    pub fn with_home(home_dir: PathBuf) -> Self {
        Self { home_dir }
    }

    fn projects_dir(&self) -> PathBuf {
        self.home_dir.join(".claude").join("projects")
    }
}

/// Claude Code, CC-Mirror and Qoder keep roots one level below projects/.
/// Only a session's subagents/ subtree can contain nested transcripts.
fn project_transcripts(projects: &Path) -> Vec<PathBuf> {
    fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> + '_ {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => Some(entries),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                log::error!("cannot read project directory '{}': {e}", dir.display());
                None
            }
        };
        entries
            .into_iter()
            .flatten()
            .filter_map(|entry| match entry {
                Ok(item) => Some(item.path()),
                Err(e) => {
                    log::error!("cannot read entry in '{}': {e}", dir.display());
                    None
                }
            })
    }

    let mut files = Vec::new();
    for project in entries(projects).filter(|dir| dir.is_dir()) {
        for path in entries(&project) {
            if path.extension().is_some_and(|ext| ext == "jsonl") && path.is_file() {
                files.push(path);
            } else if path.is_dir() {
                let children = path.join("subagents");
                if children.is_dir() {
                    files.extend(crate::provider::util::collect_subagent_jsonl_files(
                        &children,
                    ));
                }
            }
        }
    }
    files
}

fn transcript_root(path: &Path) -> PathBuf {
    subagents_ancestor(path)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.with_extension(""))
}

pub(super) fn scan_transcripts(
    projects: &Path,
    known: &HashMap<String, SourceState>,
    format: parser::TranscriptFormat,
    titles: &HashMap<String, String>,
) -> ScanOutcome {
    let mut to_parse = Vec::new();
    let mut unchanged_source_paths = Vec::new();
    for path in project_transcripts(projects) {
        let title = if subagents_ancestor(&path).is_some() {
            parser::subagent_title(&path)
        } else {
            path.file_stem()
                .and_then(|id| id.to_str())
                .and_then(|id| titles.get(id))
                .cloned()
        };
        let key = path.to_string_lossy();
        if known
            .get(key.as_ref())
            .is_some_and(|state| parser::is_current(&path, state, title.as_deref()))
        {
            unchanged_source_paths.push(key.into_owned());
        } else {
            to_parse.push((path, title));
        }
    }
    let mut parsed: Vec<_> = to_parse
        .into_par_iter()
        .filter_map(|(path, title)| parser::parse_session_with_title(&path, format, title))
        .collect();

    // Claude subagents can replay the parent's requests. Reconcile the whole
    // family if a transcript gained messages, changed or disappeared. Empty
    // placeholders have no indexed requests and do not invalidate siblings.
    if format == parser::TranscriptFormat::Claude && !unchanged_source_paths.is_empty() {
        let unchanged: HashSet<_> = unchanged_source_paths.iter().collect();
        let mut dirty: HashSet<_> = parsed
            .iter()
            .map(|s| transcript_root(Path::new(&s.meta.source_path)))
            .collect();
        for path in known.keys() {
            if !unchanged.contains(path) && Path::new(path).starts_with(projects) {
                dirty.insert(transcript_root(Path::new(path)));
            }
        }
        if !dirty.is_empty() {
            let siblings: Vec<_> = unchanged_source_paths
                .extract_if(.., |path| dirty.contains(&transcript_root(Path::new(path))))
                .collect();
            parsed.par_extend(
                siblings
                    .par_iter()
                    .filter_map(|path| parser::parse_session_file(Path::new(path))),
            );
        }
    }
    parsed.sort_unstable_by(|a, b| a.meta.source_path.cmp(&b.meta.source_path));
    ScanOutcome {
        parsed,
        unchanged_source_paths,
    }
}

impl SessionProvider for ClaudeProvider {
    fn provider(&self) -> Provider {
        Provider::Claude
    }

    fn source_roots(&self) -> Vec<PathBuf> {
        vec![self.projects_dir()]
    }

    fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
        self.scan_incremental(&HashMap::new())
            .map(|scan| scan.parsed)
    }

    fn scan_incremental(
        &self,
        known: &HashMap<String, SourceState>,
    ) -> Result<ScanOutcome, ProviderError> {
        Ok(scan_transcripts(
            &self.projects_dir(),
            known,
            parser::TranscriptFormat::Claude,
            &HashMap::new(),
        ))
    }

    fn load_messages(
        &self,
        _session_id: &str,
        source_path: &str,
    ) -> Result<LoadedSession, ProviderError> {
        let path = PathBuf::from(source_path);

        let parsed = parser::parse_session_file(&path).ok_or_else(|| {
            ProviderError::Parse(format!(
                "failed to parse Claude session file '{}'",
                path.display()
            ))
        })?;

        // <persisted-output> tags are kept as-is on the message stream.
        // The frontend resolves the referenced file lazily via the
        // `resolve_persisted_output` command when the user actually views
        // the relevant tool result, avoiding O(N·M) string scans + N
        // synchronous fs reads at session-open time on huge sessions.
        Ok(LoadedSession::from_parsed(parsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const PARENT_ID: &str = "11111111-1111-4111-a111-111111111111";

    fn user_line(text: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}},"timestamp":"2026-06-07T10:00:00.000Z","cwd":"/home/user/my-project","sessionId":"{PARENT_ID}","uuid":"u1"}}"#
        )
    }

    /// Fake `~/.claude/projects` tree with a parent session, a plain
    /// subagent, and a Workflow agent nested under subagents/workflows/.
    fn fake_home_with_workflow_agent() -> TempDir {
        let home = TempDir::new().expect("temp home must be created");
        let project_dir = home.path().join(".claude/projects/-home-user-my-project");
        let workflows_dir = project_dir.join(format!("{PARENT_ID}/subagents/workflows/wf_1"));
        let subagents_dir = project_dir.join(format!("{PARENT_ID}/subagents"));
        fs::create_dir_all(&workflows_dir).expect("workflow dir must be created");

        fs::write(
            project_dir.join(format!("{PARENT_ID}.jsonl")),
            user_line("parent session"),
        )
        .expect("parent jsonl must be written");
        fs::write(
            subagents_dir.join("agent-aaaaaaaaaaaaaaaaa.jsonl"),
            user_line("plain subagent"),
        )
        .expect("plain subagent jsonl must be written");
        fs::write(
            workflows_dir.join("agent-bbbbbbbbbbbbbbbbb.jsonl"),
            user_line("workflow subagent"),
        )
        .expect("workflow subagent jsonl must be written");
        home
    }

    #[test]
    fn scan_all_includes_workflow_nested_subagents() {
        let home = fake_home_with_workflow_agent();
        let provider = ClaudeProvider::with_home(home.path().to_path_buf());

        let sessions = provider.scan_all().expect("scan must succeed");
        let mut ids: Vec<&str> = sessions.iter().map(|s| s.meta.id.as_str()).collect();
        ids.sort_unstable();

        assert_eq!(
            ids,
            vec![
                PARENT_ID,
                "agent-aaaaaaaaaaaaaaaaa",
                "agent-bbbbbbbbbbbbbbbbb",
            ]
        );
    }

    #[test]
    fn workflow_agent_links_parent_and_inherits_project_path() {
        let home = fake_home_with_workflow_agent();
        let provider = ClaudeProvider::with_home(home.path().to_path_buf());

        let sessions = provider.scan_all().expect("scan must succeed");
        let workflow_agent = sessions
            .iter()
            .find(|s| s.meta.id == "agent-bbbbbbbbbbbbbbbbb")
            .expect("workflow agent must be scanned");

        assert_eq!(workflow_agent.meta.parent_id.as_deref(), Some(PARENT_ID));
        assert!(workflow_agent.meta.is_sidechain);
        assert_eq!(workflow_agent.meta.project_path, "/home/user/my-project");
    }
}
