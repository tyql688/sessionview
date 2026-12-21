//! Qoder stores project transcripts in `projects/<slug>/<session>.jsonl` and
//! children in `<session>/subagents/agent-*.jsonl`. Desktop titles come
//! from `chat_sessions` in the same home's Qoder database. A child's title
//! comes from its own `.meta.json`. Both participate in incremental indexing.
//!
//! The Claude-format reader handles content blocks and tool pairing. Qoder
//! adds inline images, runtime configuration, API errors and compaction usage.
//! Completed calls count once even when Qoder withholds token counters.
//! Only measured usage contributes to token and cache totals.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::models::Provider;
use crate::provider::{
    LoadedSession, ParsedSession, ProviderError, ScanOutcome, SessionProvider, SourceState,
};
use crate::providers::claude::parser::{self, TranscriptFormat};

mod desktop;
pub(crate) mod usage;

pub(crate) struct Descriptor;
impl crate::provider::ProviderDescriptor for Descriptor {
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
        Some("6")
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

/// Only the primary profile belongs to the installed desktop app. A CLI
/// started in a fresh terminal must also be able to find an extra home.
#[cfg(target_os = "macos")]
pub(crate) fn resume_on_mac(id: &str, source: &Path, command: &mut String) -> Option<String> {
    let home = dirs::home_dir()?;
    let primary = default_config_dir()?;
    let installed = Path::new("/Applications/Qoder.app").is_dir()
        || home.join("Applications/Qoder.app").is_dir();
    mac_target(id, source, &primary, &home, installed, command)
}

#[cfg(target_os = "macos")]
fn mac_target(
    id: &str,
    source: &Path,
    primary: &Path,
    home: &Path,
    installed: bool,
    command: &mut String,
) -> Option<String> {
    let projects = source.parent()?.parent()?;
    if !projects.ends_with("projects") {
        return None;
    }
    let config = projects.parent()?;
    if config != home.join(".qoder") {
        let path = crate::services::terminal::shell_escape(config.to_str()?);
        *command = format!("qoder --config-dir {path} --resume {id}");
    }
    (installed && config == primary).then(|| format!("qoder://chat/open?sessionId={id}"))
}

/// A title can change independently of the transcript's size and timestamp.
pub(crate) fn source_stamp(metadata: &fs::Metadata, title: Option<&str>) -> i64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let Ok(modified) = metadata.modified() else {
        return 0;
    };
    let mut hash = DefaultHasher::new();
    (modified, title).hash(&mut hash);
    (hash.finish() & i64::MAX as u64) as i64
}

fn is_current(path: &Path, known: &SourceState, title: Option<&str>) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if metadata.len() != known.size || known.mtime == 0 {
        return false;
    }
    known.mtime == source_stamp(&metadata, title)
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
}

impl SessionProvider for QoderProvider {
    fn provider(&self) -> Provider {
        Provider::Qoder
    }

    fn source_roots(&self) -> Vec<PathBuf> {
        vec![self.projects_dir.clone()]
    }

    fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
        Ok(self.scan_incremental(&HashMap::new())?.parsed)
    }

    fn scan_incremental(
        &self,
        known: &HashMap<String, SourceState>,
    ) -> Result<ScanOutcome, ProviderError> {
        let mut to_parse = Vec::new();
        let mut unchanged_source_paths = Vec::new();
        let titles = desktop::titles(&self.projects_dir).unwrap_or_else(|error| {
            log::warn!(
                "Cannot read Qoder desktop titles for '{}': {error}",
                self.projects_dir.display()
            );
            HashMap::new()
        });
        for file in super::claude::project_transcripts(&self.projects_dir) {
            let path = file.to_string_lossy();
            let title = if crate::provider::util::subagents_ancestor(&file).is_some() {
                parser::subagent_title(&file)
            } else {
                file.file_stem()
                    .and_then(|id| id.to_str())
                    .and_then(|id| titles.get(id))
                    .cloned()
            };
            if known
                .get(path.as_ref())
                .is_some_and(|state| is_current(&file, state, title.as_deref()))
            {
                unchanged_source_paths.push(path.into_owned());
            } else {
                to_parse.push((file, title));
            }
        }
        let parsed: Vec<ParsedSession> = to_parse
            .into_par_iter()
            .filter_map(|(path, title)| {
                parser::parse_session_with_title(&path, TranscriptFormat::Qoder, title)
            })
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
