//! Qoder (international) session provider.
//!
//! Qoder persists each session under its user configuration directory in
//! Claude Code's JSONL wire format. The docs put the default root at
//! `~/.qoder/projects/<processed-project-path>/`; the installed desktop app
//! resolves `QODER_CONFIG_DIR` first and otherwise joins `QODER_CLI_HOME`
//! (or the user home) with `.qoder` (app bundle, product metadata):
//!
//! ```text
//! ~/.qoder/projects/<project-slug>/
//!   <session-id>.jsonl                       # root transcript
//!   <session-id>/state.json                  # opaque session state
//!   <session-id>/compression-v2/state.json   # opaque context cache
//!   <session-id>/subagents/agent-<agentId>.jsonl       # delegated child
//!   <session-id>/subagents/agent-<agentId>.meta.json   # child title/type sidecar
//!   <session-id>/subagents/task-<taskId>.json          # background task state
//!   memory/*.md                              # project memory, not a session
//! ```
//!
//! Transcripts are parsed by `providers::claude::parser`
//! (`TranscriptFormat::Qoder`): records are Claude Code's `user` /
//! `assistant` turns with `text`, `thinking`, `tool_use`, `tool_result`, and
//! `image` blocks, `custom-title` / `ai-title` records, and Claude-shaped
//! `toolUseResult` payloads whose `agentId` names the `subagents/agent-*.jsonl`
//! child. Qoder-specific wire facts handled by this provider:
//!
//! - `image` blocks carry their own `source` (`url` or `base64`), rendered
//!   inline as `[Image: source: ...]`.
//! - `system` records include `api_retry` retry diagnostics.
//! - `message.usage` token counters are all zero: Qoder's runtime receives
//!   real counts but strips them before persisting (recorded counts appear
//!   only when `QODER_EXPOSE_TOKEN_USAGE` is set, and are preferred when
//!   present). Per-call usage is estimated locally from the visible
//!   transcript (chars/4, the Antigravity convention) and emitted as a usage
//!   event plus a message-attached `token_usage`; the running context
//!   restarts at each compaction boundary. The prompt is split the way the
//!   other providers report usage (uncached `input_tokens` vs
//!   `cache_read_input_tokens`): a call inside the runtime's 5-minute
//!   `cache_control: ephemeral` TTL reads the previous prompt from cache and
//!   the new content counts as input; first calls, TTL expiry, and
//!   compaction resets have no cached prefix.
//!   `compact_boundary`'s `compactUsage` carries real tokens (a
//!   cache-inclusive prompt total); the record names no model, so the event is
//!   attributed to the model in effect for the session (`runtime-config.model`
//!   or the last assistant record, mirroring DSH's compaction fallback).
//! - `state.json`, `compression-v2/`, `subagents/task-*.json`, and `memory/`
//!   are excluded from discovery and freshness: changing them cannot alter
//!   the normalized session. Only the transcripts are indexed; the child
//!   `.meta.json` is read while parsing its transcript for the title.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::models::Provider;
use crate::provider::{
    LoadedSession, ParsedSession, ProviderError, ScanOutcome, SessionProvider, SourceState,
    partition_files_by_freshness,
};
use crate::providers::claude::parser::{self, TranscriptFormat};

pub(crate) struct Descriptor;
impl crate::provider::ProviderDescriptor for Descriptor {
    // Documented resume form (docs.qoder.com/cli/sessions): `qoder -r <id>` /
    // `qoder --resume <id>`.
    fn resume_command(&self, session_id: &str, _variant_name: Option<&str>) -> Option<String> {
        Some(format!("qoder --resume {session_id}"))
    }
    fn display_key(&self, _variant_name: Option<&str>) -> String {
        "qoder".into()
    }
    fn sort_order(&self) -> u32 {
        16
    }
    fn color(&self) -> &'static str {
        "#8b5cf6"
    }
    fn cli_command(&self) -> &'static str {
        "qoder"
    }
    fn parser_revision(&self) -> Option<&'static str> {
        Some("2")
    }
}

fn default_config_dir() -> Option<PathBuf> {
    resolve_config_dir(
        std::env::var_os("QODER_CONFIG_DIR"),
        std::env::var_os("QODER_CLI_HOME"),
        dirs::home_dir(),
    )
}

/// `$QODER_CONFIG_DIR`, else `($QODER_CLI_HOME or home)/.qoder` — the root
/// the Qoder CLI and desktop app share.
fn resolve_config_dir(
    qoder_config_dir: Option<OsString>,
    qoder_cli_home: Option<OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(custom) = qoder_config_dir.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(custom));
    }
    let base = match qoder_cli_home.filter(|value| !value.is_empty()) {
        Some(cli_home) => PathBuf::from(cli_home),
        None => home?,
    };
    Some(base.join(".qoder"))
}

pub struct QoderProvider {
    projects_dir: PathBuf,
}

impl QoderProvider {
    pub fn new() -> Option<Self> {
        let config_dir = default_config_dir()?;
        Some(Self::with_projects_dir(config_dir.join("projects")))
    }

    /// Provider for `home`'s `.qoder` tree (extra-home contract).
    pub(crate) fn for_home(home: &Path) -> Self {
        Self::with_projects_dir(home.join(".qoder").join("projects"))
    }

    /// Test constructor: point the provider at an arbitrary `projects` root.
    pub fn with_projects_dir(projects_dir: PathBuf) -> Self {
        Self { projects_dir }
    }

    fn collect_jsonl_files(&self) -> Vec<PathBuf> {
        if !self.projects_dir.exists() {
            return Vec::new();
        }
        let mut all_files: Vec<PathBuf> = Vec::new();
        let project_dirs = match fs::read_dir(&self.projects_dir) {
            Ok(d) => d,
            Err(e) => {
                log::warn!(
                    "cannot read Qoder projects dir '{}': {e}",
                    self.projects_dir.display()
                );
                return Vec::new();
            }
        };
        for entry in project_dirs {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            let project_dir = entry.path();
            if !project_dir.is_dir() {
                continue;
            }
            let files = match fs::read_dir(&project_dir) {
                Ok(f) => f,
                Err(_) => continue,
            };
            for file_entry in files {
                let file_entry = match file_entry {
                    Ok(e) => e,
                    Err(_) => continue,
                };
                let file_path = file_entry.path();
                if file_path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    all_files.push(file_path);
                } else if file_path.is_dir() {
                    let subagents_dir = file_path.join("subagents");
                    if subagents_dir.is_dir() {
                        all_files.extend(crate::provider::util::collect_subagent_jsonl_files(
                            &subagents_dir,
                        ));
                    }
                }
            }
        }
        all_files
    }
}

impl SessionProvider for QoderProvider {
    fn provider(&self) -> Provider {
        Provider::Qoder
    }

    fn source_roots(&self) -> Vec<PathBuf> {
        vec![self.projects_dir.clone()]
    }

    fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
        let all_files = self.collect_jsonl_files();
        let sessions: Vec<ParsedSession> = all_files
            .par_iter()
            .filter_map(|path| parser::parse_session_file_for(path, TranscriptFormat::Qoder))
            .collect();
        Ok(sessions)
    }

    fn scan_incremental(
        &self,
        known: &HashMap<String, SourceState>,
    ) -> Result<ScanOutcome, ProviderError> {
        let all_files = self.collect_jsonl_files();
        let (to_parse, unchanged_source_paths) = partition_files_by_freshness(all_files, known);
        let parsed: Vec<ParsedSession> = to_parse
            .par_iter()
            .filter_map(|path| parser::parse_session_file_for(path, TranscriptFormat::Qoder))
            .collect();
        Ok(ScanOutcome {
            parsed,
            unchanged_source_paths,
        })
    }

    fn load_messages(
        &self,
        session_id: &str,
        source_path: &str,
    ) -> Result<LoadedSession, ProviderError> {
        let path = PathBuf::from(source_path);
        let parsed =
            parser::parse_session_file_for(&path, TranscriptFormat::Qoder).ok_or_else(|| {
                ProviderError::Parse(format!(
                    "failed to parse Qoder session file '{}'",
                    path.display()
                ))
            })?;
        if parsed.meta.id != session_id {
            return Err(ProviderError::Parse(format!(
                "Qoder session file '{}' does not contain session '{session_id}'",
                path.display()
            )));
        }
        Ok(LoadedSession::from_parsed(parsed))
    }
}

#[cfg(test)]
mod record_tests;
#[cfg(test)]
mod tests;
