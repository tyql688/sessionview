use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufReader, ErrorKind};
use std::path::Path;

/// One home's history, shared by all transcripts in a scan. Explicit session
/// identities win; ambiguous prompt and path hints do not invent a workspace.
#[derive(Default)]
pub(in crate::providers::antigravity) struct WorkspaceIndex {
    by_id: HashMap<String, String>,
    by_prompt: HashMap<String, Option<String>>,
    roots: BTreeSet<String>,
}

impl WorkspaceIndex {
    pub(in crate::providers::antigravity) fn load(path: &Path) -> Self {
        let mut index = Self::default();
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    log::warn!(
                        "failed to read Antigravity history '{}': {error}",
                        path.display()
                    );
                }
                return index;
            }
        };
        crate::provider::util::for_each_jsonl_record(
            BufReader::new(file),
            path,
            |_, row: Value| {
                if let Some(workspace) = row
                    .get("workspace")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    index.roots.insert(workspace.to_string());
                    if let Some(id) = row.get("conversationId").and_then(Value::as_str) {
                        index.by_id.insert(id.to_string(), workspace.to_string());
                    }
                    if let Some(prompt) = row.get("display").and_then(Value::as_str) {
                        index
                            .by_prompt
                            .entry(prompt.trim().to_string())
                            .and_modify(|known| {
                                if known.as_deref() != Some(workspace) {
                                    *known = None;
                                }
                            })
                            .or_insert_with(|| Some(workspace.to_string()));
                    }
                }
                std::ops::ControlFlow::Continue(())
            },
        );
        index
    }

    pub(super) fn resolve(
        &self,
        conversation_id: &str,
        first_user_message: Option<&str>,
        invoked_workspace: Option<&str>,
        candidate_paths: &[String],
    ) -> Option<String> {
        if let Some(workspace) = self.by_id.get(conversation_id) {
            return Some(workspace.clone());
        }
        if let Some(workspace) = invoked_workspace.filter(|s| !s.is_empty()) {
            return Some(workspace.to_string());
        }
        if let Some(workspace) = first_user_message.and_then(|s| self.by_prompt.get(s.trim())) {
            if let Some(workspace) = workspace {
                return Some(workspace.clone());
            }
            log::warn!(
                "Antigravity session '{conversation_id}' matches multiple history workspaces; skipping its prompt hint"
            );
        }
        let candidates: BTreeSet<&String> = candidate_paths
            .iter()
            .filter_map(|path| {
                self.roots
                    .iter()
                    .filter(|root| Path::new(path).starts_with(root))
                    .max_by_key(|root| Path::new(root).components().count())
            })
            .collect();
        match candidates.len() {
            1 => candidates.first().map(|root| (*root).clone()),
            0 => None,
            _ => {
                log::warn!(
                    "Antigravity session '{conversation_id}' references multiple workspaces; leaving its project unknown"
                );
                None
            }
        }
    }
}

pub(super) fn extract_absolute_paths_from_value(val: &Value, paths: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let trimmed = s.trim_matches('"').trim_matches('\'');
            if !trimmed.is_empty() && Path::new(trimmed).is_absolute() {
                paths.push(trimmed.to_string());
            }
        }
        Value::Array(arr) => {
            for item in arr {
                extract_absolute_paths_from_value(item, paths);
            }
        }
        Value::Object(obj) => {
            for (_, item) in obj {
                extract_absolute_paths_from_value(item, paths);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_resolution_prefers_identity_and_rejects_ambiguous_hints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, concat!(
            "{\"conversationId\":\"root\",\"workspace\":\"/projects/app\",\"display\":\"review\"}\n",
            "{\"conversationId\":\"nested\",\"workspace\":\"/projects/app/nested\",\"display\":\"review\"}\n",
            "{\"conversationId\":\"other\",\"workspace\":\"/projects/other\",\"display\":\"other task\"}\n",
        )).unwrap();
        let index = WorkspaceIndex::load(&path);
        assert_eq!(
            index.resolve("root", Some("review"), None, &[]).as_deref(),
            Some("/projects/app")
        );
        assert_eq!(index.resolve("missing", Some("review"), None, &[]), None);
        assert_eq!(
            index
                .resolve("missing", Some("review"), Some("/explicit"), &[])
                .as_deref(),
            Some("/explicit")
        );
        assert_eq!(
            index
                .resolve("missing", None, None, &["/projects/app/nested/a.rs".into()])
                .as_deref(),
            Some("/projects/app/nested")
        );
        assert_eq!(
            index.resolve(
                "missing",
                None,
                None,
                &["/projects/application/a.rs".into()]
            ),
            None
        );
        assert_eq!(
            index.resolve(
                "missing",
                None,
                None,
                &["/projects/app/a.rs".into(), "/projects/other/b.rs".into()]
            ),
            None
        );
    }
}
