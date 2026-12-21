//! Qoder writes one usage object at the end of a possibly multi-record model call.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::models::{Message, MessageRole, TokenUsage};
use crate::provider::UsageEvent;

struct ClosedCall {
    event: usize,
    message: usize,
    estimated: bool,
}

#[derive(Default)]
pub(crate) struct QoderUsage {
    pub(crate) events: Vec<UsageEvent>,
    pub(crate) active_model: Option<String>,
    pub(crate) partial_context: bool,
    pub(crate) seen_compactions: HashSet<String>,
    calls: HashMap<String, ClosedCall>,
    context_chars: usize,
    turn_chars: usize,
    turn_message_id: Option<String>,
    previous_prompt_tokens: u64,
    previous_call_epoch: Option<i64>,
}

impl QoderUsage {
    pub(crate) fn set_model(&mut self, model: &str) {
        if self.active_model.as_deref() != Some(model) {
            self.active_model = Some(model.to_owned());
            self.previous_call_epoch = None;
        }
    }

    pub(crate) fn add_context(&mut self, text: &str) {
        // Rendered image keys, paths and placeholders are not prompt text.
        self.context_chars += text
            .lines()
            .filter(|line| !(line.starts_with("[Image") && line.ends_with(']')))
            .map(|line| line.chars().count())
            .sum::<usize>();
    }

    /// A replay can supply real counters for a previously zeroed call. Replace
    /// the estimate on both surfaces, even if the measurement is smaller.
    pub(crate) fn update_closed_call(
        &mut self,
        id: &str,
        measured: Option<&TokenUsage>,
        messages: &mut [Message],
    ) -> bool {
        let Some(call) = self.calls.get_mut(id) else {
            return false;
        };
        let Some(usage) = measured else {
            return true;
        };
        let message = &mut messages[call.message];
        if call.estimated
            || message
                .token_usage
                .as_ref()
                .is_none_or(|u| usage.cumulative_rank() > u.cumulative_rank())
        {
            let event = &mut self.events[call.event];
            event.input_tokens = u64::from(usage.input_tokens);
            event.output_tokens = u64::from(usage.output_tokens);
            event.cache_read_input_tokens = u64::from(usage.cache_read_input_tokens);
            event.cache_creation_input_tokens = u64::from(usage.cache_creation_input_tokens);
            message.token_usage = Some(usage.clone());
            call.estimated = false;
        }
        true
    }

    pub(crate) fn record_call(
        &mut self,
        msg: &Value,
        output: &[Message],
        timestamp: Option<&str>,
        recorded: Option<TokenUsage>,
        target: usize,
    ) -> Option<TokenUsage> {
        let id = msg["id"].as_str().filter(|id| !id.is_empty());
        if let Some(model) = msg["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            self.set_model(model);
        }
        let chars = output
            .iter()
            .map(|m| match m.role {
                MessageRole::Assistant => m.content.chars().count(),
                MessageRole::Tool => m.tool_input.as_deref().map_or(0, |s| s.chars().count()),
                MessageRole::System => m
                    .content
                    .strip_prefix("[thinking]\n")
                    .map_or(0, |s| s.chars().count()),
                _ => 0,
            })
            .sum();
        let counters = &msg["usage"];
        let zeroed = counters["input_tokens"].as_u64() == Some(0)
            && counters["output_tokens"].as_u64() == Some(0);
        let estimated = self.record_output(id, chars, zeroed || recorded.is_some(), timestamp);
        let measured = recorded.is_some();
        let usage = recorded.or(estimated)?;
        if let Some(id) = id {
            self.calls.insert(
                id.to_owned(),
                ClosedCall {
                    event: self.events.len(),
                    message: target,
                    estimated: !measured,
                },
            );
        }
        self.events.push(UsageEvent {
            codex_service_tier: None,
            timestamp: timestamp.unwrap_or_default().to_owned(),
            model: self.active_model.clone().unwrap_or_default(),
            turn_count: 1,
            input_tokens: u64::from(usage.input_tokens),
            output_tokens: u64::from(usage.output_tokens),
            cache_read_input_tokens: u64::from(usage.cache_read_input_tokens),
            cache_creation_input_tokens: u64::from(usage.cache_creation_input_tokens),
            usage_hash: id.map(str::to_string),
            cost_usd: None,
            cost_is_estimate: false,
        });
        Some(usage)
    }

    /// Compaction replaces the prompt with a summary; the running context
    /// and the cached prefix restart from the summary turn that follows.
    pub(crate) fn reset_context(&mut self) {
        self.partial_context = false;
        self.context_chars = 0;
        self.turn_message_id = None;
        self.turn_chars = 0;
        self.previous_prompt_tokens = 0;
        self.previous_call_epoch = None;
    }

    /// Account one assistant record's generated characters. Qoder puts the
    /// call's `message.usage` on the last record of a message id, so
    /// `closes_call` marks the record that yields the estimated usage.
    fn record_output(
        &mut self,
        message_id: Option<&str>,
        chars: usize,
        closes_call: bool,
        timestamp: Option<&str>,
    ) -> Option<TokenUsage> {
        if self.turn_message_id.as_deref() != message_id {
            self.turn_message_id = message_id.map(str::to_string);
            self.turn_chars = 0;
        }
        self.turn_chars += chars;
        self.context_chars += chars;
        if !closes_call || self.partial_context || self.turn_chars == 0 {
            return None;
        }
        let prompt_chars = self.context_chars - self.turn_chars;
        let prompt_tokens = (prompt_chars / 4).max(usize::from(prompt_chars > 0)) as u64;
        let output_tokens = (self.turn_chars / 4).max(1) as u32;
        self.turn_chars = 0;
        const CACHE_TTL_SECONDS: i64 = 5 * 60;
        let now = timestamp.and_then(crate::provider::util::parse_rfc3339_epoch_seconds);
        let cache_fresh = self.active_model.is_some()
            && self
                .previous_call_epoch
                .zip(now)
                .is_some_and(|(previous, now)| (0..=CACHE_TTL_SECONDS).contains(&(now - previous)));
        let cache_read = if cache_fresh {
            prompt_tokens.min(self.previous_prompt_tokens)
        } else {
            0
        };
        self.previous_prompt_tokens = prompt_tokens;
        self.previous_call_epoch = now;
        Some(TokenUsage {
            // Uncached new input, matching how the other providers report
            // `input_tokens` next to `cache_read_input_tokens`; Qoder records
            // no cache-write accounting on estimated calls.
            input_tokens: (prompt_tokens - cache_read) as u32,
            output_tokens,
            cache_creation_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
            cache_read_input_tokens: cache_read as u32,
        })
    }
}
