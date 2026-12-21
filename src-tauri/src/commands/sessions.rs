use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use serde::Serialize;

use crate::db::Database;
use crate::error::{CommandError, CommandResult};
use crate::models::{Message, Provider, SessionDetail, SessionMeta, TokenTotals};
use crate::services::load_cancel;
use crate::services::load_session_meta;
use crate::services::session_view::{
    LoadRequest, SessionSearchText, SessionTurnOutline, build_session_search_text,
    build_session_turn_outline, session_window_bounds, subagent_meta_title, with_load_guard,
};

use super::AppState;
use super::maintenance::{IndexUpdate, Start};
use super::session_tail::try_tail_fast_path;

/// Sentinel error returned when a load was cancelled mid-flight. Mapped
/// to a typed string the frontend can ignore (rather than show as an
/// error toast).
const CANCEL_ERROR: &str = "__sessionview_load_canceled__";

pub(super) fn canceled_error() -> anyhow::Error {
    anyhow!(CANCEL_ERROR)
}

/// Window of messages from a cached parsed session. `total` reflects the
/// full message count so the frontend can compute scroll metrics without
/// loading every message.
#[derive(Serialize, Clone)]
pub struct SessionMessagesWindow {
    pub total: usize,
    pub start: usize,
    pub messages: Vec<Message>,
    pub parse_warning_count: u32,
    pub token_totals: TokenTotals,
}

/// Initial session-open payload: metadata plus the newest message window.
/// This lets the frontend open a session with one IPC / one meta lookup while
/// keeping the paged window endpoint available for older-message loads.
#[derive(Serialize, Clone)]
pub struct SessionOpenWindow {
    pub meta: SessionMeta,
    pub window: SessionMessagesWindow,
}

pub async fn reindex(state: AppState) -> CommandResult<usize> {
    let guard = match state
        .maintenance
        .start_or_join(|pass| Some(pass.indexed))
        .await
    {
        Start::Run(guard) => guard,
        Start::Joined(indexed) => return Ok(indexed),
    };

    super::blocking(move || -> anyhow::Result<usize> {
        let indexed = state.indexer.reindex()?;
        guard.finish(IndexUpdate {
            indexed,
            pricing: None,
        });
        Ok(indexed)
    })
    .await
}

pub async fn reindex_providers(
    providers: Vec<String>,
    aggressive: Option<bool>,
    state: AppState,
) -> CommandResult<usize> {
    let Some(guard) = state.maintenance.try_acquire().await else {
        return Err(CommandError::from(anyhow!(
            "maintenance task already running"
        )));
    };

    let worker_state = state.clone();
    super::blocking(move || -> anyhow::Result<usize> {
        let _guard = guard;
        let filter: Vec<crate::models::Provider> = providers
            .iter()
            .filter_map(|s| crate::models::Provider::parse(s))
            .collect();
        if filter.is_empty() {
            return Ok(0);
        }
        Ok(worker_state
            .indexer
            .reindex_providers(Some(&filter), aggressive.unwrap_or(false))?)
    })
    .await
}

pub async fn get_tree(state: AppState) -> CommandResult<Vec<crate::models::TreeNode>> {
    super::blocking(move || state.indexer.build_tree()).await
}

pub async fn get_session_detail(
    session_id: String,
    request_seq: Option<u64>,
    state: AppState,
) -> CommandResult<SessionDetail> {
    super::blocking(move || -> anyhow::Result<SessionDetail> {
        let meta = load_session_meta(&state.db, &session_id).map_err(anyhow::Error::msg)?;
        let source_path = meta.source_path.clone();
        let request = LoadRequest {
            id: None,
            seq: request_seq,
        };
        with_load_guard(&state, &session_id, &source_path, request, |_flag| {
            let mut meta = meta;
            let read = load_session_view(&state, &mut meta)?;
            Ok(SessionDetail {
                meta,
                messages: (*read.messages).clone(),
                parse_warning_count: read.parse_warning_count,
            })
        })
    })
    .await
}

pub async fn get_session_meta(
    session_id: String,
    state: AppState,
) -> CommandResult<Option<SessionMeta>> {
    super::blocking(move || -> anyhow::Result<Option<SessionMeta>> {
        match load_session_meta(&state.db, &session_id) {
            Ok(meta) => Ok(Some(meta)),
            Err(crate::services::error::ServiceError::SessionNotFound(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    })
    .await
}

pub async fn get_session_open_window(
    session_id: String,
    offset: i64,
    limit: usize,
    request_id: Option<String>,
    request_seq: Option<u64>,
    state: AppState,
) -> CommandResult<SessionOpenWindow> {
    super::blocking(move || -> anyhow::Result<SessionOpenWindow> {
        let mut meta = load_session_meta(&state.db, &session_id).map_err(anyhow::Error::msg)?;
        let source_path = meta.source_path.clone();
        with_load_guard(
            &state,
            &session_id,
            &source_path,
            LoadRequest {
                id: request_id.as_deref(),
                seq: request_seq,
            },
            |_flag| {
                // Same tail fast path as `get_session_messages_window`, but the
                // token totals are also reflected into the returned metadata so
                // the frontend doesn't need a separate meta request.
                if let Some(window) = try_tail_fast_path(&state, &meta, offset, limit, &session_id)?
                {
                    apply_token_totals(&mut meta, window.token_totals);
                    return Ok(SessionOpenWindow { meta, window });
                }

                let read = load_session_view(&state, &mut meta)?;
                let window = build_session_messages_window(
                    &read.messages,
                    read.parse_warning_count,
                    read.token_totals,
                    offset,
                    limit,
                );
                Ok(SessionOpenWindow { meta, window })
            },
        )
    })
    .await
}

pub async fn get_session_messages_window(
    session_id: String,
    offset: i64,
    limit: usize,
    request_id: Option<String>,
    request_seq: Option<u64>,
    state: AppState,
) -> CommandResult<SessionMessagesWindow> {
    super::blocking(move || -> anyhow::Result<SessionMessagesWindow> {
        let mut meta = load_session_meta(&state.db, &session_id).map_err(anyhow::Error::msg)?;
        let source_path = meta.source_path.clone();
        with_load_guard(
            &state,
            &session_id,
            &source_path,
            LoadRequest {
                id: request_id.as_deref(),
                seq: request_seq,
            },
            |_flag| {
                // Fast path: when the frontend asks for a tail-of-file window
                // (negative offset) and the cache hasn't seen this session yet,
                // skip the full-file parse by reading only the trailing bytes.
                // See `session_tail::try_tail_fast_path` for provider eligibility
                // and background-promote setup.
                if let Some(window) = try_tail_fast_path(&state, &meta, offset, limit, &session_id)?
                {
                    return Ok(window);
                }

                let read = load_session_view(&state, &mut meta)?;
                Ok(build_session_messages_window(
                    &read.messages,
                    read.parse_warning_count,
                    read.token_totals,
                    offset,
                    limit,
                ))
            },
        )
    })
    .await
}

pub async fn get_session_turn_outline(
    session_id: String,
    request_seq: Option<u64>,
    state: AppState,
) -> CommandResult<SessionTurnOutline> {
    super::blocking(move || -> anyhow::Result<SessionTurnOutline> {
        let meta = load_session_meta(&state.db, &session_id).map_err(anyhow::Error::msg)?;
        let source_path = meta.source_path.clone();
        // Guard under a dedicated key: window fetches (scroll paging, search
        // jumps, minimap reveals) cancel by plain session id, and on huge
        // sessions the multi-second outline parse would lose that race every
        // time — the minimap simply never appeared. Opening a different
        // session doesn't need to cancel this either; a stale result is
        // discarded by the frontend version check.
        let outline_guard_key = format!("{session_id}#outline");
        let request = LoadRequest {
            id: None,
            seq: request_seq,
        };
        with_load_guard(&state, &outline_guard_key, &source_path, request, |_flag| {
            let messages = load_messages_cached(&state, &meta)?.messages;
            if load_cancel::is_canceled() {
                return Err(canceled_error());
            }

            Ok(build_session_turn_outline(messages.as_ref()))
        })
    })
    .await
}

/// The session's searchable dialogue for in-session search, taken from the
/// same cached parse as the message windows so indices line up. No load
/// guard: requests for a session are identical, so none cancels another and
/// concurrent ones share one parse; window fetches cannot cancel it either.
pub async fn get_session_search_text(
    session_id: String,
    state: AppState,
) -> CommandResult<SessionSearchText> {
    super::blocking(move || -> anyhow::Result<SessionSearchText> {
        let meta = load_session_meta(&state.db, &session_id).map_err(anyhow::Error::msg)?;
        let messages = load_messages_cached(&state, &meta)?.messages;
        Ok(build_session_search_text(messages.as_ref()))
    })
    .await
}

pub async fn cancel_session_load(
    session_id: String,
    request_id: Option<String>,
    state: AppState,
) -> CommandResult<()> {
    let map = match state.load_tokens.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some(token) = map.get(&session_id) {
        let matches_request = match request_id.as_deref() {
            Some(id) => token.request_id.as_deref() == Some(id),
            None => token.request_id.is_none(),
        };
        if matches_request {
            load_cancel::cancel(&token.flag);
        }
    }
    Ok(())
}

pub async fn get_child_sessions(
    parent_id: String,
    state: AppState,
) -> CommandResult<Vec<SessionMeta>> {
    super::blocking(move || -> anyhow::Result<Vec<SessionMeta>> {
        let mut sessions = state
            .db
            .get_child_sessions(&parent_id)
            .context("failed to load child sessions")?;
        hydrate_variant_names(&mut sessions);
        for session in &mut sessions {
            if !matches!(session.provider, Provider::Claude | Provider::Qoder)
                || !session.is_sidechain
                || session.title != "Untitled"
            {
                continue;
            }
            if let Some(title) = subagent_meta_title(&session.source_path) {
                session.title = title;
            }
        }
        Ok(sessions)
    })
    .await
}

pub async fn get_child_session_counts(
    parent_ids: Vec<String>,
    state: AppState,
) -> CommandResult<HashMap<String, u64>> {
    super::blocking(move || {
        state
            .db
            .child_session_counts(&parent_ids)
            .context("failed to load child session counts")
    })
    .await
}

pub async fn rename_session(
    session_id: String,
    new_title: String,
    state: AppState,
) -> CommandResult<()> {
    super::blocking(move || {
        state
            .db
            .rename_session(&session_id, &new_title)
            .context("failed to rename session")
    })
    .await
}

pub async fn get_session_count(state: AppState) -> CommandResult<u64> {
    let count = super::blocking(move || {
        state
            .db
            .session_count()
            .context("failed to get session count")
    })
    .await?;
    Ok(count)
}

pub async fn toggle_favorite(session_id: String, state: AppState) -> CommandResult<bool> {
    super::blocking(move || -> anyhow::Result<bool> {
        let is_fav = state
            .db
            .is_favorite(&session_id)
            .context("failed to check favorite")?;

        if is_fav {
            state
                .db
                .remove_favorite(&session_id)
                .context("failed to remove favorite")?;
            Ok(false)
        } else {
            state
                .db
                .add_favorite(&session_id)
                .context("failed to add favorite")?;
            Ok(true)
        }
    })
    .await
}

pub async fn list_recent_sessions(
    limit: usize,
    state: AppState,
) -> CommandResult<Vec<SessionMeta>> {
    super::blocking(move || -> anyhow::Result<Vec<SessionMeta>> {
        let mut sessions = state
            .db
            .list_recent_sessions(limit)
            .context("failed to list recent sessions")?;
        hydrate_variant_names(&mut sessions);
        Ok(sessions)
    })
    .await
}

pub async fn list_favorites(state: AppState) -> CommandResult<Vec<SessionMeta>> {
    super::blocking(move || -> anyhow::Result<Vec<SessionMeta>> {
        let mut sessions = state
            .db
            .list_favorites()
            .context("failed to list favorites")?;
        hydrate_variant_names(&mut sessions);
        Ok(sessions)
    })
    .await
}

pub async fn is_favorite(session_id: String, state: AppState) -> CommandResult<bool> {
    super::blocking(move || {
        state
            .db
            .is_favorite(&session_id)
            .context("failed to check favorite")
    })
    .await
}

pub(crate) fn load_detail(session_id: &str, db: &Database) -> anyhow::Result<SessionDetail> {
    let mut meta = load_session_meta(db, session_id).map_err(anyhow::Error::msg)?;
    let size = std::fs::metadata(&meta.source_path).map_or(meta.file_size_bytes, |file| file.len());
    let loaded = load_messages_from_provider(db, &meta.provider, session_id, &meta.source_path)?;
    reconcile_loaded_usage(db, &mut meta, size, &loaded.messages, loaded.token_totals)?;
    Ok(SessionDetail {
        meta,
        messages: loaded.messages,
        parse_warning_count: loaded.parse_warning_count,
    })
}

pub(super) struct SessionRead {
    pub(super) messages: Arc<Vec<Message>>,
    parse_warning_count: u32,
    token_totals: TokenTotals,
    size: u64,
}

fn load_session_view(state: &AppState, meta: &mut SessionMeta) -> anyhow::Result<SessionRead> {
    let mut read = load_messages_cached(state, meta)?;
    if load_cancel::is_canceled() {
        return Err(canceled_error());
    }
    read.token_totals = reconcile_loaded_usage(
        &state.db,
        meta,
        read.size,
        &read.messages,
        read.token_totals,
    )?;
    Ok(read)
}

/// Load messages either from the in-memory cache or by re-parsing the
/// source file. Returns an `Arc` so cache hits and full-detail clones
/// share the parsed data without an extra copy. Concurrent loads of one
/// session share a single parse (`SessionCache::get_or_load`).
///
/// Honors the thread-local cancel flag installed by `with_load_guard`:
/// the parser may bail out mid-line-loop and return an empty/partial
/// result, which we surface here as `canceled_error()` so callers can
/// distinguish "user navigated away" from a real parse failure.
pub(super) fn load_messages_cached(
    state: &AppState,
    meta: &SessionMeta,
) -> anyhow::Result<SessionRead> {
    if load_cancel::is_canceled() {
        return Err(canceled_error());
    }

    if meta.source_path.is_empty() {
        let loaded = load_messages_from_provider_or_canceled(
            &state.db,
            &meta.provider,
            &meta.id,
            &meta.source_path,
        )?;
        return Ok(SessionRead {
            messages: Arc::new(loaded.messages),
            parse_warning_count: loaded.parse_warning_count,
            token_totals: loaded.token_totals,
            size: meta.file_size_bytes,
        });
    }

    let source = std::fs::metadata(&meta.source_path).ok();
    let mtime = source.as_ref().and_then(|m| m.modified().ok());
    let size = source
        .as_ref()
        .map_or(meta.file_size_bytes, std::fs::Metadata::len);

    let cached = state
        .session_cache
        .get_or_load(
            &session_cache_key(meta, size),
            &meta.source_path,
            mtime,
            || load_messages_from_provider(&state.db, &meta.provider, &meta.id, &meta.source_path),
        )
        .map_err(|error| {
            if load_cancel::is_canceled() {
                canceled_error()
            } else {
                error
            }
        })?;
    Ok(SessionRead {
        messages: cached.messages,
        parse_warning_count: cached.parse_warning_count,
        token_totals: cached.token_totals,
        size,
    })
}

pub(super) fn session_cache_key(meta: &SessionMeta, size: u64) -> String {
    format!(
        "{}:{}:{size}:{}",
        meta.provider.key(),
        meta.id,
        meta.source_path
    )
}

/// An active transcript can grow between index passes, even when only usage
/// records were appended. Keep the deduplicated index totals for the indexed
/// snapshot and use the full parse for a newer one.
fn reconcile_loaded_usage(
    db: &Database,
    meta: &mut SessionMeta,
    size: u64,
    messages: &[Message],
    loaded: TokenTotals,
) -> anyhow::Result<TokenTotals> {
    let changed = matches!(
        meta.provider,
        Provider::Claude | Provider::CcMirror | Provider::Codex | Provider::Qoder
    ) && (messages.len() != meta.message_count as usize
        || size != meta.file_size_bytes);
    let totals = if changed {
        meta.message_count = messages.len().try_into()?;
        meta.file_size_bytes = size;
        if let Some(parent_id) = meta.claude_parent_id()
            && loaded != TokenTotals::default()
            && messages.iter().any(|message| message.usage_hash.is_some())
            && let Some(parent) = db.get_session(parent_id)?
            && parent.provider == meta.provider
            && Path::new(&parent.source_path).try_exists()?
        {
            // The pending index pass will attribute replayed requests to the parent.
            let parent = parent
                .provider
                .require_runtime()?
                .load_messages(&parent.id, &parent.source_path)?;
            let requests: HashSet<_> = parent
                .messages
                .iter()
                .filter_map(|message| message.usage_hash.as_deref())
                .collect();
            crate::models::token_totals_excluding(messages, &requests)
        } else {
            loaded
        }
    } else {
        // A child consisting entirely of parent replays has no usage rows.
        let fallback = if meta.claude_parent_id().is_some() {
            TokenTotals::default()
        } else {
            loaded
        };
        indexed_or_loaded_token_totals(db, &meta.id, fallback)?
    };
    apply_token_totals(meta, totals);
    Ok(totals)
}

fn apply_token_totals(meta: &mut SessionMeta, totals: TokenTotals) {
    meta.input_tokens = totals.input_tokens;
    meta.output_tokens = totals.output_tokens;
    meta.cache_read_tokens = totals.cache_read_tokens;
    meta.cache_write_tokens = totals.cache_write_tokens;
}

fn build_session_messages_window(
    messages: &[Message],
    parse_warning_count: u32,
    token_totals: TokenTotals,
    offset: i64,
    limit: usize,
) -> SessionMessagesWindow {
    let total = messages.len();
    let (start, end) = session_window_bounds(total, offset, limit);
    SessionMessagesWindow {
        total,
        start,
        messages: messages[start..end].to_vec(),
        parse_warning_count,
        token_totals,
    }
}

pub(super) fn indexed_or_loaded_token_totals(
    db: &Database,
    session_id: &str,
    loaded_totals: TokenTotals,
) -> anyhow::Result<TokenTotals> {
    db.get_session_token_totals(session_id)
        .with_context(|| format!("failed to load token totals for session {session_id}"))
        .map(|totals| totals.unwrap_or(loaded_totals))
}

fn hydrate_variant_names(sessions: &mut [SessionMeta]) {
    crate::providers::cc_mirror::hydrate_variant_names(sessions);
}

pub(super) fn load_messages_from_provider(
    db: &Database,
    provider: &Provider,
    session_id: &str,
    source_path: &str,
) -> anyhow::Result<crate::provider::LoadedSession> {
    let mut loaded = provider
        .require_runtime()?
        .load_messages(session_id, source_path)
        .context("failed to load messages")?;
    crate::services::image_cache::ImageCacheService::new(db.data_dir())
        .cache_embedded(
            &loaded.messages,
            &std::mem::take(&mut loaded.embedded_images),
        )
        .context("failed to cache session images")?;
    Ok(loaded)
}

/// Like `load_messages_from_provider`, but if the parser bailed out due
/// to the thread-local cancel flag (returning `None`/parse error), we
/// surface `canceled_error()` instead of the parse error so the
/// frontend sentinel check (`isLoadCanceledError`) suppresses the
/// "failed to parse" toast on tab-switch races.
fn load_messages_from_provider_or_canceled(
    db: &Database,
    provider: &Provider,
    session_id: &str,
    source_path: &str,
) -> anyhow::Result<crate::provider::LoadedSession> {
    if load_cancel::is_canceled() {
        return Err(canceled_error());
    }
    match load_messages_from_provider(db, provider, session_id, source_path) {
        Ok(loaded) => {
            if load_cancel::is_canceled() {
                Err(canceled_error())
            } else {
                Ok(loaded)
            }
        }
        Err(e) => {
            if load_cancel::is_canceled() {
                Err(canceled_error())
            } else {
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests;
