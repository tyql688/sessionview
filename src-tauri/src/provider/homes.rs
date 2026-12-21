//! Extra home directories.
//!
//! Providers resolve their data from the user's home (`~/.claude`,
//! `~/.local/share/opencode`, …) plus per-tool env overrides. A WSL process
//! can also reach the Windows side's trees under `/mnt/c/Users/<name>`, so
//! `SESSIONVIEW_EXTRA_HOMES` (a PATH-style list) names further homes to index
//! with the same binary.
//!
//! [`runtime`] builds each provider from its primary instance — exactly what
//! a single-home process uses, env overrides included — plus one instance per
//! extra home at the tool's default layout there. Without extra homes the
//! primary instance is the runtime itself; otherwise [`MultiHome`] fans the
//! trait out over all of them.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::models::Provider;

use super::{
    LoadedSession, ParsedSession, ProviderError, ScanOutcome, SessionProvider, SourceState,
};

const EXTRA_HOMES_ENV: &str = "SESSIONVIEW_EXTRA_HOMES";

/// Homes listed in `SESSIONVIEW_EXTRA_HOMES`, read once per process.
pub(crate) fn extra_homes() -> &'static [PathBuf] {
    static EXTRA_HOMES: OnceLock<Vec<PathBuf>> = OnceLock::new();
    EXTRA_HOMES.get_or_init(|| match std::env::var_os(EXTRA_HOMES_ENV) {
        Some(value) => parse_extra_homes(&value, dirs::home_dir().as_deref()),
        None => Vec::new(),
    })
}

/// The real home followed by every extra home: each directory whose tool
/// trees this process indexes.
pub(crate) fn all_homes() -> Vec<PathBuf> {
    dirs::home_dir()
        .into_iter()
        .chain(extra_homes().iter().cloned())
        .collect()
}

/// Split a PATH-style list, dropping empty entries, repeats, and the real
/// home (already the primary). Relative entries would resolve against the
/// working directory and a filesystem root would allowlist the whole disk
/// for file reads, so both are skipped with a warning. A home that does not
/// exist yet is kept (a mount may appear later) but reported.
fn parse_extra_homes(value: &OsStr, home: Option<&Path>) -> Vec<PathBuf> {
    let home = home.map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    let mut homes: Vec<PathBuf> = Vec::new();
    for entry in std::env::split_paths(value) {
        if entry.as_os_str().is_empty() {
            continue;
        }
        if !entry.is_absolute() || entry.parent().is_none() {
            log::warn!(
                "ignoring {EXTRA_HOMES_ENV} entry '{}': a home must be an absolute path below the filesystem root",
                entry.display()
            );
            continue;
        }
        let entry = entry.canonicalize().unwrap_or(entry);
        if entry.parent().is_none() {
            log::warn!("ignoring {EXTRA_HOMES_ENV} entry resolving to the filesystem root");
            continue;
        }
        if home.as_ref() == Some(&entry) || homes.contains(&entry) {
            continue;
        }
        if !entry.is_dir() {
            log::warn!(
                "{EXTRA_HOMES_ENV} entry '{}' is not a directory yet",
                entry.display()
            );
        }
        homes.push(entry);
    }
    homes
}

/// Build one provider's runtime from its primary instance and `for_home`,
/// which yields the instances reading another home's default tool layout.
pub(crate) fn runtime<P, I>(
    primary: Option<P>,
    for_home: impl Fn(&Path) -> I,
) -> Option<Box<dyn SessionProvider>>
where
    P: SessionProvider + 'static,
    I: IntoIterator<Item = P>,
{
    runtime_with_homes(extra_homes(), primary, for_home)
}

fn runtime_with_homes<P, I>(
    extra_homes: &[PathBuf],
    primary: Option<P>,
    for_home: impl Fn(&Path) -> I,
) -> Option<Box<dyn SessionProvider>>
where
    P: SessionProvider + 'static,
    I: IntoIterator<Item = P>,
{
    let mut instances: Vec<Box<dyn SessionProvider>> = primary
        .into_iter()
        .chain(extra_homes.iter().flat_map(|home| for_home(home)))
        .map(|provider| Box::new(provider) as Box<dyn SessionProvider>)
        .collect();
    if instances.len() <= 1 {
        return instances.pop();
    }
    Some(Box::new(MultiHome { instances }))
}

/// One provider fanned out over its per-home instances, primary first.
///
/// - Scans concatenate in instance order. The index holds one row per
///   session id, so an id surfaced twice in one pass (overlapping trees, a
///   history copied between homes) keeps its first occurrence and the rest
///   are skipped with a warning. Unchanged sources reserve their indexed
///   identities in the same order, keeping ownership stable across scans
///   and process restarts.
/// - A scan error from the primary instance fails the scan as it would in a
///   single-home process. An extra home's error is logged and that home is
///   skipped for the pass, so an unreadable mount cannot stall the rest; its
///   indexed sessions stay while their files remain on disk.
/// - Loads route to the instance owning the longest source root that
///   contains the session's source path; a path no root claims goes to the
///   primary instance, as in a single-home process.
struct MultiHome {
    instances: Vec<Box<dyn SessionProvider>>,
}

impl MultiHome {
    fn route(&self, source_path: &str) -> &dyn SessionProvider {
        let path = Path::new(source_path);
        let mut best: Option<(usize, &dyn SessionProvider)> = None;
        for instance in &self.instances {
            for root in instance.source_roots() {
                let depth = root.components().count();
                if path.starts_with(&root) && best.is_none_or(|(best_depth, _)| depth > best_depth)
                {
                    best = Some((depth, instance.as_ref()));
                }
            }
        }
        best.map_or(self.instances[0].as_ref(), |(_, instance)| instance)
    }
}

impl SessionProvider for MultiHome {
    fn provider(&self) -> Provider {
        self.instances[0].provider()
    }

    fn source_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in self
            .instances
            .iter()
            .flat_map(|instance| instance.source_roots())
        {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        roots
    }

    fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
        Ok(self.scan_incremental(&HashMap::new())?.parsed)
    }

    fn scan_incremental(
        &self,
        known: &HashMap<String, SourceState>,
    ) -> Result<ScanOutcome, ProviderError> {
        let mut parsed = Vec::new();
        let mut unchanged_source_paths = Vec::new();
        let mut seen_unchanged = HashSet::new();
        let mut owners = HashMap::new();
        let mut failed_roots = Vec::new();
        for (index, instance) in self.instances.iter().enumerate() {
            let outcome = match instance.scan_incremental(known) {
                Ok(outcome) => outcome,
                Err(error) if index > 0 => {
                    failed_roots.extend(instance.source_roots());
                    log::warn!(
                        "skipping an extra home for {} this pass ({:?}): {error}",
                        self.provider().key(),
                        instance.source_roots()
                    );
                    continue;
                }
                Err(error) => return Err(error),
            };
            for path in outcome.unchanged_source_paths {
                if let Some(state) = known.get(&path) {
                    for id in &state.session_ids {
                        owners.entry(id.clone()).or_insert_with(|| path.clone());
                    }
                }
                if seen_unchanged.insert(path.clone()) {
                    unchanged_source_paths.push(path);
                }
            }
            for session in outcome.parsed {
                match owners.entry(session.meta.id.clone()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(session.meta.source_path.clone());
                        parsed.push(session);
                    }
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        log::warn!(
                            "{} session '{}' found in both '{}' and '{}'; indexing the first",
                            self.provider().key(),
                            session.meta.id,
                            entry.get(),
                            session.meta.source_path
                        );
                    }
                }
            }
        }
        // A shared database may also contain IDs previously claimed by a different home.
        // Reconsider those hidden copies when their indexed owner loses the session.
        if !unchanged_source_paths.is_empty()
            && known.iter().any(|(path, state)| {
                state.session_ids.iter().any(|id| !owners.contains_key(id))
                    && !failed_roots
                        .iter()
                        .any(|root| Path::new(path).starts_with(root))
            })
        {
            return self.scan_incremental(&HashMap::new());
        }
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
        self.route(source_path)
            .load_messages(session_id, source_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Message;
    use crate::providers::dsh::DshProvider;

    #[test]
    fn parse_extra_homes_skips_empty_repeated_relative_root_and_real_home() {
        let base = std::env::temp_dir();
        let (real, a, b) = (base.join("real"), base.join("a"), base.join("b"));
        let root = base.ancestors().last().unwrap().to_path_buf();
        let joined = std::env::join_paths([
            a.clone(),
            PathBuf::new(),
            real.clone(),
            PathBuf::from("relative").join("home"),
            root,
            b.clone(),
            a.clone(),
        ])
        .unwrap();
        assert_eq!(parse_extra_homes(&joined, Some(&real)), vec![a, b]);
    }

    #[cfg(unix)]
    #[test]
    fn parse_extra_homes_resolves_aliases_and_rejects_a_root_alias() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let alias = temp.path().join("alias");
        let root_alias = temp.path().join("root-alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        std::os::unix::fs::symlink("/", &root_alias).unwrap();
        let paths = std::env::join_paths([&home, &alias, &root_alias]).unwrap();
        assert_eq!(
            parse_extra_homes(&paths, None),
            vec![home.canonicalize().unwrap()]
        );
        assert!(parse_extra_homes(&paths, Some(&home)).is_empty());
    }

    /// Records which instance served a load.
    struct Named {
        name: &'static str,
        root: PathBuf,
    }

    impl SessionProvider for Named {
        fn provider(&self) -> Provider {
            Provider::Claude
        }
        fn source_roots(&self) -> Vec<PathBuf> {
            vec![self.root.clone()]
        }
        fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
            Ok(Vec::new())
        }
        fn load_messages(&self, _: &str, _: &str) -> Result<LoadedSession, ProviderError> {
            Ok(LoadedSession::new(vec![Message::user(self.name)]))
        }
    }

    fn served_by(runtime: &dyn SessionProvider, source_path: &Path) -> String {
        runtime
            .load_messages("id", source_path.to_string_lossy().as_ref())
            .unwrap()
            .messages[0]
            .content
            .clone()
    }

    #[test]
    fn without_extra_homes_the_primary_is_the_runtime() {
        let base = std::env::temp_dir();
        let runtime = runtime_with_homes(
            &[],
            Some(Named {
                name: "primary",
                root: base.join("home").join(".claude"),
            }),
            |_| -> [Named; 0] { unreachable!("no extra homes") },
        )
        .unwrap();
        assert_eq!(
            served_by(runtime.as_ref(), &base.join("x.jsonl")),
            "primary"
        );
        assert!(runtime_with_homes::<Named, [Named; 0]>(&[], None, |_| []).is_none());
    }

    #[test]
    fn loads_route_to_the_longest_owning_root_else_the_primary() {
        let base = std::env::temp_dir();
        let (home, extra) = (base.join("home"), base.join("extra"));
        let runtime = runtime_with_homes(
            std::slice::from_ref(&extra),
            Some(Named {
                name: "primary",
                root: home.join(".claude"),
            }),
            |home| {
                [
                    Named {
                        name: "extra",
                        root: home.join(".claude"),
                    },
                    Named {
                        name: "extra-projects",
                        root: home.join(".claude").join("projects"),
                    },
                ]
            },
        )
        .unwrap();
        let served = |path: PathBuf| served_by(runtime.as_ref(), &path);
        assert_eq!(served(home.join(".claude").join("x.jsonl")), "primary");
        assert_eq!(served(extra.join(".claude").join("todo.json")), "extra");
        assert_eq!(
            served(extra.join(".claude").join("projects").join("x.jsonl")),
            "extra-projects"
        );
        // A sibling whose name merely extends a root's last component.
        assert_eq!(served(extra.join(".claude-old").join("x.jsonl")), "primary");
        assert_eq!(served(base.join("gone").join("x.jsonl")), "primary");
    }

    /// A home whose scan always fails (an unreadable mount).
    struct Unreadable;

    impl SessionProvider for Unreadable {
        fn provider(&self) -> Provider {
            Provider::Dsh
        }
        fn source_roots(&self) -> Vec<PathBuf> {
            Vec::new()
        }
        fn scan_all(&self) -> Result<Vec<ParsedSession>, ProviderError> {
            Err(ProviderError::Parse("permission denied".into()))
        }
        fn load_messages(&self, _: &str, _: &str) -> Result<LoadedSession, ProviderError> {
            Err(ProviderError::Parse("permission denied".into()))
        }
    }

    #[test]
    fn an_unreadable_extra_home_does_not_stall_the_primary() {
        let primary = tempfile::tempdir().unwrap();
        write_dsh_session(primary.path(), "s-primary", "from primary");
        let runtime = MultiHome {
            instances: vec![
                Box::new(DshProvider::for_home(primary.path())),
                Box::new(Unreadable),
            ],
        };
        assert_eq!(runtime.scan_all().unwrap().len(), 1);
        assert_eq!(
            runtime
                .scan_incremental(&HashMap::new())
                .unwrap()
                .parsed
                .len(),
            1
        );

        let failing_primary = MultiHome {
            instances: vec![
                Box::new(Unreadable),
                Box::new(DshProvider::for_home(primary.path())),
            ],
        };
        assert!(failing_primary.scan_all().is_err());
    }

    fn write_dsh_session(home: &Path, id: &str, prompt: &str) -> PathBuf {
        let dir = home
            .join(".dsh")
            .join("sessions")
            .join("--tmp-p--")
            .join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        std::fs::write(
            &path,
            format!(
                r#"{{"type":"session","version":0,"id":"{id}","createdAt":1786865077879,"cwd":"/tmp/proj"}}
{{"type":"user/message","seq":1,"time":1786865078000,"data":{{"content":[{{"type":"text","text":"{prompt}"}}],"source":{{"kind":"user"}}}}}}
"#
            ),
        )
        .unwrap();
        path
    }

    fn dsh_runtime(primary: &Path, extra: &Path) -> Box<dyn SessionProvider> {
        runtime_with_homes(
            &[extra.to_path_buf()],
            Some(DshProvider::for_home(primary)),
            |home| [DshProvider::for_home(home)],
        )
        .unwrap()
    }

    #[test]
    fn scans_cover_every_home_and_loads_route_back() {
        let primary = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let primary_log = write_dsh_session(primary.path(), "s-primary", "from primary");
        let extra_log = write_dsh_session(extra.path(), "s-extra", "from extra");
        let runtime = dsh_runtime(primary.path(), extra.path());

        assert_eq!(runtime.provider(), Provider::Dsh);
        let parsed = runtime.scan_all().unwrap();
        let ids: Vec<&str> = parsed.iter().map(|s| s.meta.id.as_str()).collect();
        assert_eq!(ids, ["s-primary", "s-extra"]);

        let known: HashMap<String, SourceState> = parsed
            .iter()
            .map(|session| {
                (
                    session.meta.source_path.clone(),
                    SourceState {
                        session_ids: Vec::new(),
                        size: session.meta.file_size_bytes,
                        mtime: session.source_mtime,
                        title: Some(session.meta.title.clone()),
                    },
                )
            })
            .collect();
        let outcome = runtime.scan_incremental(&known).unwrap();
        assert!(outcome.parsed.is_empty());
        assert_eq!(outcome.unchanged_source_paths.len(), 2);

        for (id, log, prompt) in [
            ("s-primary", &primary_log, "from primary"),
            ("s-extra", &extra_log, "from extra"),
        ] {
            let loaded = runtime
                .load_messages(id, log.to_string_lossy().as_ref())
                .unwrap();
            assert_eq!(loaded.messages[0].content, prompt);
        }
        assert_eq!(runtime.source_roots().len(), 2);
    }

    #[test]
    fn a_session_id_in_two_homes_indexes_the_primary_copy_once() {
        let primary = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let primary_log = write_dsh_session(primary.path(), "s-same", "primary copy");
        write_dsh_session(extra.path(), "s-same", "extra copy");
        let runtime = dsh_runtime(primary.path(), extra.path());

        let full = runtime.scan_all().unwrap();
        let incremental = runtime.scan_incremental(&HashMap::new()).unwrap().parsed;
        for parsed in [full, incremental] {
            assert_eq!(parsed.len(), 1);
            assert_eq!(
                parsed[0].meta.source_path,
                primary_log.to_string_lossy().as_ref()
            );
        }
    }

    #[test]
    fn unchanged_shared_database_takes_over_a_retired_session() {
        use crate::providers::opencode::OpenCodeProvider;
        use rusqlite::Connection;

        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary.db");
        let extra = temp.path().join("extra.db");
        for (path, ids) in [
            (&primary, &["shared"][..]),
            (&extra, &["shared", "extra"][..]),
        ] {
            let db = Connection::open(path).unwrap();
            db.execute_batch("
                CREATE TABLE session(id TEXT, title TEXT, directory TEXT, time_created INT, time_updated INT, parent_id TEXT, project_id TEXT);
                CREATE TABLE project(id TEXT, worktree TEXT, name TEXT);
                CREATE TABLE message(id TEXT, session_id TEXT, time_created INT, data TEXT);
                CREATE TABLE part(message_id TEXT, session_id TEXT, time_created INT, data TEXT);
            ").unwrap();
            for id in ids {
                db.execute("INSERT INTO session VALUES (?1, ?1, '/tmp/project', 1000, 2000, NULL, 'sample')", [id]).unwrap();
            }
        }
        let runtime = MultiHome {
            instances: [&primary, &extra]
                .map(|path| {
                    Box::new(OpenCodeProvider::with_db_path(path.clone()))
                        as Box<dyn SessionProvider>
                })
                .into(),
        };
        let db = crate::db::Database::open(&temp.path().join("index")).unwrap();
        let sync = || {
            let known = db.source_states_for_provider("opencode").unwrap();
            let scan = runtime.scan_incremental(&known).unwrap();
            db.sync_provider_snapshot(
                &Provider::OpenCode,
                &scan.parsed,
                false,
                &scan.unchanged_source_paths,
            )
            .unwrap();
        };
        sync();
        assert_eq!(
            db.get_session("shared").unwrap().unwrap().source_path,
            primary.to_string_lossy()
        );
        std::fs::rename(&primary, primary.with_extension("moved")).unwrap();
        sync();
        for id in ["shared", "extra"] {
            assert_eq!(
                db.get_session(id).unwrap().unwrap().source_path,
                extra.to_string_lossy()
            );
        }
    }

    #[test]
    fn incremental_scans_keep_the_same_owner_after_restart() {
        let primary = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let index = tempfile::tempdir().unwrap();
        let primary_log = write_dsh_session(primary.path(), "s-same", "primary copy");
        write_dsh_session(extra.path(), "s-same", "extra copy");
        let db = crate::db::Database::open(index.path()).unwrap();

        for _ in 0..3 {
            let runtime = dsh_runtime(primary.path(), extra.path());
            let known = db.source_states_for_provider("dsh").unwrap();
            let outcome = runtime.scan_incremental(&known).unwrap();
            db.sync_provider_snapshot(
                &Provider::Dsh,
                &outcome.parsed,
                false,
                &outcome.unchanged_source_paths,
            )
            .unwrap();
            let stored = db.get_session("s-same").unwrap().unwrap();
            assert_eq!(stored.source_path, primary_log.to_string_lossy());
            assert_eq!(stored.title, "primary copy");
        }
    }
}
