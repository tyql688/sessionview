//! Codex may write both a response record and a token-count snapshot.
//! Pair them within one turn, using the snapshot's accounting timestamp
//! and the record's response ID. A cumulative-only snapshot can include
//! a compaction response when their thread totals match. Turn changes and
//! compaction markers end pairing. Unpaired samples keep their own usage.
//! Repeated cumulative totals do not advance the ledger.

use std::path::Path;

use serde_json::Value;

use crate::models::{Message, MessageRole, TokenUsage};
use crate::provider::UsageEvent;

use super::{CodexLine, CodexScanAccum};

pub(super) fn extract_codex_model(value: &Value) -> Option<String> {
    [
        "/model",
        "/info/model",
        "/info/model_name",
        "/metadata/model",
    ]
    .into_iter()
    .find_map(|key| value.pointer(key)?.as_str().filter(|s| !s.is_empty()))
    .map(str::to_owned)
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(in crate::providers::codex) struct CodexRawUsageCounts {
    pub(super) input: u64,
    pub(super) cache_read: u64,
    pub(super) cache_write: u64,
    pub(super) output: u64,
    pub(super) reasoning: u64,
    pub(super) total: u64,
}

impl CodexRawUsageCounts {
    pub(super) fn any_nonzero(self) -> bool {
        self.input != 0
            || self.cache_read != 0
            || self.cache_write != 0
            || self.output != 0
            || self.reasoning != 0
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(in crate::providers::codex) struct CodexUsageFingerprint {
    turn_id: Option<String>,
    model: String,
    counts: CodexRawUsageCounts,
}

pub(super) enum UsageSource {
    Record(String),
    Snapshot { cumulative_only: bool },
}

pub(super) struct PendingUsage {
    pub(super) timestamp: String,
    pub(super) turn_id: Option<String>,
    pub(super) counts: CodexRawUsageCounts,
    pub(super) total_counts: Option<CodexRawUsageCounts>,
    pub(super) service_tier: Option<String>,
    pub(super) message_count: usize,
    pub(super) source: UsageSource,
}

impl PendingUsage {
    fn pairs_with(&self, next: &Self) -> bool {
        if self.turn_id != next.turn_id {
            return false;
        }
        let totals_match = self.total_counts.is_some() && self.total_counts == next.total_counts;
        match (&self.source, &next.source) {
            (UsageSource::Record(_), UsageSource::Snapshot { cumulative_only }) => {
                self.counts == next.counts || (*cumulative_only && totals_match)
            }
            // A later record with equal counts may be a second request.
            (UsageSource::Snapshot { cumulative_only }, UsageSource::Record(_)) => {
                totals_match && (*cumulative_only || self.counts == next.counts)
            }
            _ => false,
        }
    }
}

type RawCodexUsage = (Option<String>, CodexRawUsageCounts);

fn normalize_codex_raw_usage(value: &Value) -> Option<RawCodexUsage> {
    let input = value.get("input_tokens").and_then(Value::as_u64);
    let cache_read = value
        .get("cached_input_tokens")
        .or_else(|| value.get("cache_read_input_tokens"))
        .and_then(Value::as_u64);
    let cache_write = value
        .get("cache_write_input_tokens")
        .or_else(|| value.get("cache_creation_input_tokens"))
        .or_else(|| value.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let output = value.get("output_tokens").and_then(Value::as_u64);
    let reasoning = value.get("reasoning_output_tokens").and_then(Value::as_u64);
    let total = value.get("total_tokens").and_then(Value::as_u64);
    if input.is_none()
        && cache_read.is_none()
        && cache_write.is_none()
        && output.is_none()
        && reasoning.is_none()
        && total.is_none()
    {
        return None;
    }
    let input = input.unwrap_or(0);
    let output = output.unwrap_or(0);
    let model = value
        .get("model")
        .or_else(|| value.get("model_name"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((
        model,
        CodexRawUsageCounts {
            input,
            cache_read: cache_read.unwrap_or(0),
            cache_write: cache_write.unwrap_or(0),
            output,
            reasoning: reasoning.unwrap_or(0),
            total: total.unwrap_or_else(|| input.saturating_add(output)),
        },
    ))
}

pub(super) struct TokenSnapshot {
    pub(super) model: Option<String>,
    pub(super) counts: CodexRawUsageCounts,
    pub(super) total: Option<CodexRawUsageCounts>,
    pub(super) cumulative_only: bool,
}

pub(super) fn codex_usage_from_info(
    info: &Value,
    previous_totals: &mut Option<CodexRawUsageCounts>,
) -> Option<TokenSnapshot> {
    let last = normalize_codex_raw_usage(&info["last_token_usage"]);
    let total = normalize_codex_raw_usage(&info["total_token_usage"]);
    let previous = *previous_totals;
    let totals = total.as_ref().map(|(_, counts)| *counts);
    if totals.is_some() {
        if totals == previous {
            return None;
        }
        *previous_totals = totals;
    }
    // An explicit last request stays authoritative even after a reset.
    let cumulative_only = last.is_none();
    let (model, counts) = last.or_else(|| {
        let (model, counts) = total?;
        Some((model, subtract_codex_usage(counts, previous)))
    })?;
    Some(TokenSnapshot {
        model,
        counts,
        total: totals,
        cumulative_only,
    })
}

pub(super) fn codex_token_usage_from_counts(counts: CodexRawUsageCounts) -> Option<TokenUsage> {
    if !counts.any_nonzero() {
        return None;
    }
    let Some(cache_total) = counts.cache_read.checked_add(counts.cache_write) else {
        log::warn!("skipping Codex token usage event: cache input count overflowed u64");
        return None;
    };
    if cache_total > counts.input {
        log::warn!(
            "skipping Codex token usage event: cache input {cache_total} exceeds total input {}",
            counts.input
        );
        return None;
    }

    Some(TokenUsage {
        cache_creation_1h_input_tokens: 0,
        input_tokens: token_count_to_u32("input_tokens", counts.input - cache_total)?,
        output_tokens: token_count_to_u32("output_tokens", counts.output)?,
        cache_read_input_tokens: token_count_to_u32("cache_read_input_tokens", counts.cache_read)?,
        cache_creation_input_tokens: token_count_to_u32(
            "cache_creation_input_tokens",
            counts.cache_write,
        )?,
    })
}

fn token_count_to_u32(field: &str, value: u64) -> Option<u32> {
    match u32::try_from(value) {
        Ok(value) => Some(value),
        Err(_) => {
            log::warn!("skipping Codex token usage event: {field}={value} exceeds u32");
            None
        }
    }
}

pub(super) fn add_usage_to_last_assistant(
    messages: &mut [Message],
    usage: TokenUsage,
    model: Option<String>,
) {
    let Some(last_msg) = messages
        .iter_mut()
        .rev()
        .find(|m| m.role == MessageRole::Assistant)
    else {
        return;
    };

    if last_msg.model.is_none() {
        last_msg.model = model;
    }

    if let Some(existing) = last_msg.token_usage.as_mut() {
        existing.input_tokens = existing.input_tokens.saturating_add(usage.input_tokens);
        existing.output_tokens = existing.output_tokens.saturating_add(usage.output_tokens);
        existing.cache_read_input_tokens = existing
            .cache_read_input_tokens
            .saturating_add(usage.cache_read_input_tokens);
        existing.cache_creation_input_tokens = existing
            .cache_creation_input_tokens
            .saturating_add(usage.cache_creation_input_tokens);
    } else {
        last_msg.token_usage = Some(usage);
    }
}

fn subtract_codex_usage(
    current: CodexRawUsageCounts,
    previous: Option<CodexRawUsageCounts>,
) -> CodexRawUsageCounts {
    let prev = previous.unwrap_or_default();
    CodexRawUsageCounts {
        input: current.input.saturating_sub(prev.input),
        cache_read: current.cache_read.saturating_sub(prev.cache_read),
        cache_write: current.cache_write.saturating_sub(prev.cache_write),
        output: current.output.saturating_sub(prev.output),
        reasoning: current.reasoning.saturating_sub(prev.reasoning),
        total: current.total.saturating_sub(prev.total),
    }
}

impl CodexScanAccum {
    pub(super) fn update_service_tier(&mut self, settings: &Value) {
        if let Some(value) = settings.get("service_tier") {
            self.service_tier = value.as_str().and_then(|tier| match tier {
                "default" | "standard" | "auto" | "" => None,
                "fast" => Some("priority".to_owned()),
                tier => Some(tier.to_owned()),
            });
        }
    }
    pub(super) fn owns_usage(&mut self, entry: &CodexLine, path: &Path) -> bool {
        if !self.segment_owns_usage {
            return false;
        }
        let Some(start) = self.usage_start_ordinal else {
            return true;
        };
        let Some(ordinal) = entry.ordinal else {
            log::warn!(
                "skipping Codex usage without required ordinal in '{}' at {:?}",
                path.display(),
                entry.timestamp
            );
            self.parse_warning_count = self.parse_warning_count.saturating_add(1);
            return false;
        };
        ordinal >= start
    }

    pub(super) fn begin_usage_turn(&mut self, turn_id: Option<&str>) {
        let next_turn_id = turn_id.filter(|id| !id.is_empty()).map(str::to_string);
        if self.current_turn_id != next_turn_id {
            self.flush_usage();
        }
        self.current_turn_id = next_turn_id;
    }

    pub(super) fn handle_token_usage_record(
        &mut self,
        entry: &CodexLine,
        payload: &Value,
        path: &Path,
    ) {
        if !self.owns_usage(entry, path)
            || payload
                .get("thread_id")
                .and_then(Value::as_str)
                .zip(self.owned_session_id.as_deref())
                .is_some_and(|(thread, owner)| thread != owner)
        {
            return;
        }
        let Some(response_id) = payload
            .get("response_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            self.warn_bad_token_usage_record(path, "missing response_id");
            return;
        };
        // Older compaction records identify the response without naming a turn.
        if let Some(value) = payload.get("turn_id").filter(|v| !v.is_null()) {
            let Some(turn_id) = value.as_str().filter(|id| !id.trim().is_empty()) else {
                self.warn_bad_token_usage_record(path, "invalid turn_id");
                return;
            };
            if self
                .current_turn_id
                .as_deref()
                .is_some_and(|active| active != turn_id)
            {
                self.warn_bad_token_usage_record(path, "turn_id disagrees with turn_context");
                return;
            }
            self.current_turn_id
                .get_or_insert_with(|| turn_id.to_owned());
        }
        let Some(usage_value) = payload.get("usage") else {
            self.warn_bad_token_usage_record(path, "missing usage");
            return;
        };
        let required_counts_are_valid = ["input_tokens", "output_tokens"]
            .into_iter()
            .all(|field| usage_value.get(field).and_then(Value::as_u64).is_some());
        let optional_counts_are_valid = [
            "cached_input_tokens",
            "cache_read_input_tokens",
            "cache_write_input_tokens",
            "cache_creation_input_tokens",
            "cache_write_tokens",
            "reasoning_output_tokens",
            "total_tokens",
        ]
        .into_iter()
        .all(|field| usage_value.get(field).is_none_or(Value::is_u64));
        if !required_counts_are_valid || !optional_counts_are_valid {
            self.warn_bad_token_usage_record(path, "usage token fields are not unsigned integers");
            return;
        }
        let Some((usage_model, counts)) = normalize_codex_raw_usage(usage_value) else {
            self.warn_bad_token_usage_record(path, "usage has no token fields");
            return;
        };
        let Some(timestamp) = entry.timestamp.as_ref() else {
            self.warn_bad_token_usage_record(path, "missing timestamp");
            return;
        };
        let resolved_model = extract_codex_model(usage_value)
            .or_else(|| extract_codex_model(payload))
            .or_else(|| self.current_model.clone())
            .or(usage_model);
        let Some(resolved_model) = resolved_model else {
            self.warn_bad_token_usage_record(path, "model cannot be resolved");
            return;
        };
        self.models_seen.insert(resolved_model.clone());
        if self.model.is_none() {
            self.model = Some(resolved_model.clone());
        }
        if !counts.any_nonzero() {
            return;
        }
        let fingerprint = CodexUsageFingerprint {
            turn_id: self.current_turn_id.clone(),
            model: resolved_model.clone(),
            counts,
        };
        if let Some(previous) = self.seen_token_usage_record_ids.get(response_id) {
            if previous != &fingerprint {
                self.warn_bad_token_usage_record(path, "response_id repeats with different usage");
            }
            return;
        }
        self.seen_token_usage_record_ids
            .insert(response_id.to_owned(), fingerprint);
        self.ingest_usage(
            resolved_model,
            PendingUsage {
                timestamp: timestamp.clone(),
                turn_id: self.current_turn_id.clone(),
                counts,
                total_counts: payload
                    .get("thread_token_usage")
                    .and_then(normalize_codex_raw_usage)
                    .map(|(_, counts)| counts),
                service_tier: self.service_tier.clone(),
                message_count: self.messages.len(),
                source: UsageSource::Record(response_id.to_owned()),
            },
        );
    }

    pub(super) fn ingest_usage(&mut self, model: String, sample: PendingUsage) {
        if matches!(sample.source, UsageSource::Snapshot { .. })
            && !self.seen_token_events.insert((
                sample.timestamp.clone(),
                model.clone(),
                sample.counts,
                sample.total_counts,
            ))
        {
            return;
        }
        if let Some((previous_model, previous)) = &mut self.unpaired_usage
            && *previous_model == model
            && previous.pairs_with(&sample)
        {
            match sample.source {
                UsageSource::Record(_) => previous.source = sample.source,
                UsageSource::Snapshot { .. } => {
                    previous.timestamp = sample.timestamp;
                    previous.counts = sample.counts;
                }
            }
            self.flush_usage();
            return;
        }
        self.flush_usage();
        self.unpaired_usage = Some((model, sample));
    }

    pub(super) fn flush_usage(&mut self) {
        let Some((model, sample)) = self.unpaired_usage.take() else {
            return;
        };
        let Some(usage) = codex_token_usage_from_counts(sample.counts) else {
            self.parse_warning_count = self.parse_warning_count.saturating_add(1);
            return;
        };
        let usage_hash = match sample.source {
            UsageSource::Record(id) => Some(format!("codex-response:{id}")),
            UsageSource::Snapshot { .. } => None,
        };
        self.usage_events.push(UsageEvent {
            timestamp: sample.timestamp,
            model: model.clone(),
            turn_count: 1,
            input_tokens: u64::from(usage.input_tokens),
            output_tokens: u64::from(usage.output_tokens),
            cache_read_input_tokens: u64::from(usage.cache_read_input_tokens),
            cache_creation_input_tokens: u64::from(usage.cache_creation_input_tokens),
            usage_hash,
            codex_service_tier: sample.service_tier,
            cost_is_estimate: false,
            cost_usd: None,
        });
        // Tool output or another message may arrive before the snapshot.
        if let Some(messages) = self.messages.get_mut(..sample.message_count) {
            add_usage_to_last_assistant(messages, usage, Some(model));
        }
    }

    fn warn_bad_token_usage_record(&mut self, path: &Path, reason: &str) {
        log::warn!(
            "skipping malformed Codex token_usage_record in '{}': {reason}",
            path.display()
        );
        self.parse_warning_count = self.parse_warning_count.saturating_add(1);
    }
}

#[cfg(test)]
mod tests;
