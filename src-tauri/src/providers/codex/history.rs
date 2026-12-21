//! Paginated Codex rollouts can continue the same thread in another file.
//! `history_base` retains a prefix ending at a recorded byte offset and ordinal;
//! the continuation starts at that ordinal. The database must index the logical
//! history once, with its leaf path as the source, rather than letting physical
//! files with the same session id overwrite one another on alternate scans.
//! Prefixes are immutable: appends beyond a retained boundary are not inherited.
//! Codex's wire field `history_base.thread_id` identifies the physical rollout
//! (the filename's final UUID). After a revert it differs from `session_meta.id`,
//! which remains the stable logical thread ID across every retained segment.
//! Reverts can also replace a thread with a fresh file without `history_base`.
//! Select the newest filename timestamp, then the physical UUID as a
//! tie-breaker. A referenced fork has a different logical
//! ID and must not remove its parent's independently readable session.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use memchr::memrchr;
use memmap2::Mmap;
use serde::Deserialize;
use serde_json::Value;

use super::{CodexProvider, reader};

#[derive(Clone, Deserialize)]
struct HistoryBase {
    /// Physical rollout ID, despite the protocol's historical field name.
    thread_id: String,
    end_ordinal_exclusive: u64,
    end_byte_offset: u64,
}

#[derive(Clone)]
pub(super) struct Header {
    pub(super) id: String,
    ordinal: u64,
    base: Option<HistoryBase>,
    pub(super) usage_start_ordinal: Option<u64>,
    pub(super) transcript_start_ordinal: Option<u64>,
    pub(super) is_subagent: bool,
}

pub(super) struct ResolvedHistory {
    pub(super) reader: Box<dyn BufRead>,
    pub(super) metadata: std::fs::Metadata,
    retained: HashMap<PathBuf, u64>,
    /// Only metadata at validated physical segment starts may replace identity.
    pub(super) segment_headers: HashSet<(String, u64)>,
    pub(super) header: Option<Header>,
}

impl Header {
    pub(super) fn is_continuation(&self) -> bool {
        self.base.is_some()
    }
}

pub(super) fn read_header(path: &Path) -> anyhow::Result<Option<Header>> {
    let mut first = String::new();
    reader::open(path)?.read_line(&mut first)?;
    let Ok(row) = serde_json::from_str::<Value>(&first) else {
        return Ok(None); // The ordinary parser owns malformed-record warnings.
    };
    if row.get("type").and_then(Value::as_str) != Some("session_meta") {
        return Ok(None);
    }
    let Some(id) = row.pointer("/payload/id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let base = row
        .pointer("/payload/history_base")
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value::<HistoryBase>(value.clone()))
        .transpose()
        .context("malformed Codex history_base")?;
    let ordinal = match (row.get("ordinal").and_then(Value::as_u64), &base) {
        (Some(ordinal), _) => ordinal,
        (None, None) => 0,
        (None, Some(_)) => bail!("Codex history continuation is missing its ordinal"),
    };
    Ok(Some(Header {
        id: id.to_string(),
        ordinal,
        base,
        usage_start_ordinal: row
            .pointer("/payload/forked_from_ordinal_exclusive")
            .and_then(Value::as_u64),
        transcript_start_ordinal: row
            .pointer("/payload/subagent_history_start_ordinal")
            .and_then(Value::as_u64),
        is_subagent: row
            .pointer("/payload/source/subagent/thread_spawn")
            .is_some()
            || matches!(
                row.pointer("/payload/thread_source")
                    .and_then(Value::as_str),
                Some("subagent" | "guardian_review")
            ),
    }))
}

fn headers(files: &[PathBuf]) -> anyhow::Result<HashMap<PathBuf, Header>> {
    let mut result = HashMap::new();
    for path in files {
        if let Some(header) =
            read_header(path).with_context(|| format!("reading '{}'", path.display()))?
        {
            result.insert(path.clone(), header);
        }
    }
    Ok(result)
}

fn boundary_matches(path: &Path, base: &HistoryBase) -> anyhow::Result<bool> {
    if reader::is_compressed(path) {
        let mut prefix = BufReader::new(reader::open(path)?.take(base.end_byte_offset));
        let mut last = Vec::new();
        let mut consumed = 0u64;
        loop {
            last.clear();
            let bytes = prefix.read_until(b'\n', &mut last)?;
            if bytes == 0 {
                return Ok(false);
            }
            consumed += bytes as u64;
            if consumed == base.end_byte_offset {
                break;
            }
        }
        if last.last() != Some(&b'\n') {
            return Ok(false);
        }
        let row: Value = serde_json::from_slice(&last)?;
        return Ok(row
            .get("ordinal")
            .and_then(Value::as_u64)
            .and_then(|n| n.checked_add(1))
            == Some(base.end_ordinal_exclusive));
    }
    let file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    // SAFETY: The read-only file stays open for the mapping's lifetime. Codex
    // appends to rollouts; the retained prefix is never modified by this reader.
    let map = unsafe { Mmap::map(&file) }?;
    let Ok(end) = usize::try_from(base.end_byte_offset) else {
        return Ok(false);
    };
    if end == 0 || end > map.len() || map[end - 1] != b'\n' {
        return Ok(false);
    }
    let start = memrchr(b'\n', &map[..end - 1]).map_or(0, |index| index + 1);
    let row: Value = serde_json::from_slice(&map[start..end - 1])?;
    Ok(row
        .get("ordinal")
        .and_then(Value::as_u64)
        .and_then(|n| n.checked_add(1))
        == Some(base.end_ordinal_exclusive))
}

fn history_parts(
    path: &Path,
    limit: u64,
    catalog: &HashMap<PathBuf, Header>,
    parts: &mut Vec<(PathBuf, u64)>,
) -> anyhow::Result<()> {
    if parts.len() >= 64 {
        bail!("Codex history chain exceeds 64 segments");
    }
    if let Some(header) = catalog.get(path)
        && let Some(base) = &header.base
    {
        if base.end_ordinal_exclusive != header.ordinal {
            bail!("Codex history_base ordinal does not match its continuation");
        }
        let mut candidates = Vec::new();
        for (candidate, previous) in catalog {
            let candidate_uuid = super::session_uuid_from_filename(&candidate.to_string_lossy());
            // `history_base.thread_id` identifies exactly one physical file.
            let matches_thread = candidate_uuid.as_deref() == Some(base.thread_id.as_str());
            if matches_thread
                && previous.ordinal < header.ordinal
                && boundary_matches(candidate, base)?
            {
                candidates.push(candidate);
            }
        }
        let [parent] = candidates.as_slice() else {
            bail!(
                "Codex history base resolves to {} files; expected exactly one",
                candidates.len()
            );
        };
        // Every link strictly decreases its starting ordinal, so cycles cannot
        // occur. Reserve a slot before descending to bound recursive depth.
        parts.push((path.to_path_buf(), limit));
        history_parts(parent, base.end_byte_offset, catalog, parts)?;
    } else {
        parts.push((path.to_path_buf(), limit));
    }
    Ok(())
}

pub(super) struct Catalog {
    files: Vec<PathBuf>,
    headers: HashMap<PathBuf, Header>,
    by_thread: HashMap<String, Vec<PathBuf>>,
}

impl Catalog {
    pub(super) fn read(mut files: Vec<PathBuf>) -> anyhow::Result<Self> {
        files.sort();
        let headers = headers(&files)?;
        let mut by_thread = HashMap::<String, Vec<PathBuf>>::new();
        for path in &files {
            if let Some(header) = headers.get(path) {
                by_thread
                    .entry(header.id.clone())
                    .or_default()
                    .push(path.clone());
            }
        }
        Ok(Self {
            files,
            headers,
            by_thread,
        })
    }

    pub(super) fn for_file(provider: &CodexProvider, path: &Path) -> anyhow::Result<Self> {
        let header = read_header(path)?;
        if let Some(header) = &header {
            let mut files = provider.collect_jsonl_files();
            if header.is_continuation()
                || files
                    .iter()
                    .any(|other| other != path && rollout_order_key(other, &header.id).is_some())
            {
                if !files.iter().any(|other| other == path) {
                    files.push(path.to_owned());
                }
                return Self::read(files);
            }
        }
        Ok(Self {
            files: vec![path.to_owned()],
            by_thread: HashMap::new(),
            headers: header
                .into_iter()
                .map(|header| (path.to_owned(), header))
                .collect(),
        })
    }

    pub(super) fn thread_id(&self, path: &Path) -> Option<&str> {
        self.headers.get(path).map(|h| h.id.as_str())
    }

    fn thread_files(&self, path: &Path) -> &[PathBuf] {
        self.thread_id(path)
            .and_then(|id| self.by_thread.get(id))
            .map_or(&[], Vec::as_slice)
    }

    /// A multi-file thread's bill changes when any physical segment changes, including its discarded tail.
    pub(super) fn source_stamp(
        &self,
        path: &Path,
        metadata: &std::fs::Metadata,
    ) -> anyhow::Result<i64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let siblings = self.thread_files(path);
        if siblings.len() <= 1 {
            return crate::provider::system_time_to_epoch_seconds(metadata.modified()?)
                .context("Codex source mtime is outside the supported range");
        }
        let mut stamp = DefaultHasher::new();
        for source in siblings {
            let stat = std::fs::metadata(source)?;
            source.hash(&mut stamp);
            stat.len().hash(&mut stamp);
            stat.modified()?.hash(&mut stamp);
        }
        // Reserve negative stamps for composite sources so adding a segment invalidates a single-file stamp.
        Ok(stamp.finish() as i64 | i64::MIN)
    }

    /// The active reader already includes every retained prefix. Each other physical segment owns only its own suffix.
    pub(super) fn discarded_usage(
        &self,
        path: &Path,
        history: &ResolvedHistory,
    ) -> Vec<(PathBuf, u64)> {
        self.thread_files(path)
            .iter()
            .filter(|other| other.as_path() != path)
            .map(|other| {
                (
                    other.clone(),
                    history
                        .retained
                        .get(other)
                        .copied()
                        .unwrap_or(self.headers[other].ordinal),
                )
            })
            .collect()
    }

    pub(super) fn leaves(&self) -> anyhow::Result<Vec<PathBuf>> {
        let catalog = &self.headers;
        let mut selected =
            HashMap::<&str, (&PathBuf, Option<(chrono::NaiveDateTime, String)>)>::new();
        let mut leaves = Vec::new();
        for path in &self.files {
            let Some(header) = catalog.get(path) else {
                leaves.push(path.clone());
                continue;
            };
            let key = rollout_order_key(path, &header.id);
            if let Some((previous, previous_key)) = selected.get_mut(header.id.as_str()) {
                let (Some(new_key), Some(old_key)) = (&key, previous_key.as_ref()) else {
                    bail!("multiple unrelated Codex rollouts claim the same thread id");
                };
                if new_key == old_key {
                    bail!("multiple Codex files claim the same physical rollout id");
                }
                if new_key > old_key {
                    *previous = path;
                    *previous_key = key;
                }
            } else {
                selected.insert(&header.id, (path, key));
            }
        }
        leaves.extend(selected.into_values().map(|(path, _)| path.clone()));
        leaves.sort();
        for path in &leaves {
            let mut parts = Vec::new();
            history_parts(path, std::fs::metadata(path)?.len(), catalog, &mut parts)?;
        }
        Ok(leaves)
    }
}

fn rollout_order_key(path: &Path, thread_id: &str) -> Option<(chrono::NaiveDateTime, String)> {
    let plain = reader::plain_path(path);
    let stem = plain.file_stem()?.to_str()?.strip_prefix("rollout-")?;
    let timestamp =
        chrono::NaiveDateTime::parse_from_str(stem.get(..19)?, "%Y-%m-%dT%H-%M-%S").ok()?;
    let ids = stem.get(19..)?.strip_prefix('-')?;
    let (owner, physical) = ids.split_once('_').unwrap_or((ids, ids));
    if owner.len() != 36 || !owner.eq_ignore_ascii_case(thread_id) || physical.len() != 36 {
        return None;
    }
    Some((timestamp, super::session_uuid_from_filename(physical)?))
}

impl Catalog {
    pub(super) fn open_reader(&self, path: &Path) -> anyhow::Result<ResolvedHistory> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        let file_size = metadata.len();
        let header = self.headers.get(path).cloned();
        if header
            .as_ref()
            .is_none_or(|header| !header.is_continuation())
        {
            let segment_headers = header
                .as_ref()
                .map(|header| (header.id.clone(), header.ordinal))
                .into_iter()
                .collect();
            return Ok(ResolvedHistory {
                reader: reader::from_file(path, file, file_size)?,
                segment_headers,
                metadata,
                retained: HashMap::new(),
                header,
            });
        }
        let catalog = &self.headers;
        let mut parts = Vec::new();
        let leaf_limit = if reader::is_compressed(path) {
            u64::MAX
        } else {
            file_size
        };
        history_parts(path, leaf_limit, catalog, &mut parts)?;
        let segment_headers = parts
            .iter()
            .filter_map(|(part, _)| {
                catalog
                    .get(part)
                    .map(|header| (header.id.clone(), header.ordinal))
            })
            .collect();
        let retained = parts
            .windows(2)
            .filter_map(|pair| {
                let base = catalog.get(&pair[0].0)?.base.as_ref()?;
                Some((pair[1].0.clone(), base.end_ordinal_exclusive))
            })
            .collect();
        let mut reader: Box<dyn Read> = Box::new(std::io::empty());
        for (part, limit) in parts.into_iter().rev() {
            let segment = if part == path {
                reader::from_file(&part, file.try_clone()?, file_size)?
            } else {
                reader::open(&part)?
            };
            reader = Box::new(reader.chain(segment.take(limit)));
        }
        Ok(ResolvedHistory {
            reader: Box::new(BufReader::new(reader)),
            metadata,
            retained,
            segment_headers,
            header,
        })
    }
}

#[cfg(test)]
mod tests;
