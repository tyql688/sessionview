use crate::db::Database;
use crate::models::{Provider, ProviderSnapshot};
use crate::services::error::{ServiceError, ServiceResult};
use std::path::{Path, PathBuf};

pub(crate) struct ProviderSnapshotService<'a> {
    db: &'a Database,
}

impl<'a> ProviderSnapshotService<'a> {
    pub(crate) fn new(db: &'a Database) -> Self {
        Self { db }
    }

    pub(crate) fn list(&self) -> ServiceResult<Vec<ProviderSnapshot>> {
        let counts = self
            .db
            .provider_session_counts()
            .map_err(|e| ServiceError::LoadProviderSessionCounts(e.to_string()))?;

        let mut snapshots = Vec::new();

        for provider in Provider::all() {
            let (path, exists) = match provider.build_runtime() {
                Some(runtime) => snapshot_path_info(&runtime.source_roots()),
                None => {
                    log::warn!(
                        "provider {} snapshot unavailable: HOME could not be resolved",
                        provider.key()
                    );
                    (String::new(), false)
                }
            };

            snapshots.push(ProviderSnapshot {
                key: provider.clone(),
                label: provider.label().to_string(),
                color: provider.descriptor().color().to_string(),
                sort_order: provider.descriptor().sort_order(),
                path,
                exists,
                session_count: counts.get(provider.key()).copied().unwrap_or(0),
            });
        }

        snapshots.sort_by_key(|snapshot| snapshot.sort_order);
        Ok(snapshots)
    }
}

fn snapshot_path_info(paths: &[PathBuf]) -> (String, bool) {
    let existing: Vec<_> = paths.iter().filter(|path| path.exists()).cloned().collect();
    let available = !existing.is_empty();
    let roots = if available {
        existing.as_slice()
    } else {
        paths
    };
    let path = common_source_root(roots).or_else(|| roots.first().cloned());
    (
        path.map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
        available,
    )
}

fn common_source_root(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;

    first
        .ancestors()
        .find(|candidate| paths.iter().all(|path| path.starts_with(candidate)))
        .and_then(|candidate| {
            if paths.len() > 1 && candidate.parent().is_none() {
                None
            } else {
                Some(Path::to_path_buf(candidate))
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{ProviderSnapshotService, common_source_root, snapshot_path_info};
    use crate::db::Database;
    use crate::models::Provider;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn common_source_root_returns_shared_ancestor() {
        let paths = vec![
            PathBuf::from("/tmp/.cc-mirror/a/config/projects"),
            PathBuf::from("/tmp/.cc-mirror/b/config/projects"),
        ];

        assert_eq!(
            common_source_root(&paths),
            Some(PathBuf::from("/tmp/.cc-mirror"))
        );
    }

    #[test]
    fn snapshot_path_info_uses_single_path_when_no_common_root_exists() {
        let paths = vec![
            PathBuf::from("/tmp/provider-one"),
            PathBuf::from("/var/provider-two"),
        ];

        assert_eq!(
            snapshot_path_info(&paths),
            ("/tmp/provider-one".to_string(), false)
        );
    }

    #[test]
    fn qoder_snapshot_uses_the_existing_projects_directory_in_an_extra_home() {
        let temp = TempDir::new().unwrap();
        let primary = temp.path().join("primary/.qoder/projects");
        let extra = temp.path().join("extra/.qoder/projects");
        std::fs::create_dir_all(&extra).unwrap();
        assert_eq!(
            snapshot_path_info(&[primary, extra.clone()]),
            (extra.to_string_lossy().into_owned(), true)
        );
    }

    #[test]
    fn list_returns_all_providers_in_snapshot_order() {
        let dir = TempDir::new().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let service = ProviderSnapshotService::new(&db);

        let snapshots = service.list().unwrap();
        let keys: Vec<Provider> = snapshots
            .iter()
            .map(|snapshot| snapshot.key.clone())
            .collect();

        assert_eq!(
            keys,
            vec![
                Provider::Claude,
                Provider::CcMirror,
                Provider::Codex,
                Provider::Antigravity,
                Provider::OpenCode,
                Provider::Kimi,
                Provider::Cursor,
                Provider::Pi,
                Provider::Grok,
                Provider::Dsh,
                Provider::Mcode,
                Provider::Copilot,
                Provider::CommandCode,
                Provider::Qoder,
            ]
        );
        assert_eq!(snapshots.len(), Provider::all().len());
    }
}
