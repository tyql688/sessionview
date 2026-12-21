//! Qoder writes one usage object at the end of a possibly multi-record model call.
//! Explicit zero counters identify a completed call with no measured token usage.

use std::collections::HashMap;

use serde_json::Value;

use crate::models::{Message, TokenTotals, TokenUsage};
use crate::provider::UsageEvent;

struct ClosedCall {
    event: usize,
    message: Option<usize>,
}

#[derive(Default)]
pub(crate) struct QoderUsage {
    pub(crate) events: Vec<UsageEvent>,
    pub(crate) active_model: Option<String>,
    compactions: HashMap<String, usize>,
    calls: HashMap<String, ClosedCall>,
}

/// Missing usage on a streamed content block does not close the call.
fn call_totals(raw: &Value, recorded: Option<&TokenUsage>) -> Option<TokenTotals> {
    let mut totals = TokenTotals::default();
    if let Some(usage) = recorded {
        totals.add_usage(usage);
    } else if raw["input_tokens"] != 0 || raw["output_tokens"] != 0 {
        return None;
    }
    Some(totals)
}

impl QoderUsage {
    /// A replay can supply measured counters for a call already counted.
    pub(crate) fn update_closed_call(
        &mut self,
        id: &str,
        measured: Option<&TokenUsage>,
        messages: &mut [Message],
    ) -> bool {
        let Some(call) = self.calls.get(id) else {
            return false;
        };
        let Some(usage) = measured else {
            return true;
        };
        let event = &mut self.events[call.event];
        if let Some(index) = call.message {
            let message = &mut messages[index];
            if message
                .token_usage
                .as_ref()
                .is_some_and(|u| usage.cumulative_rank() <= u.cumulative_rank())
            {
                return true;
            }
            message.token_usage = Some(usage.clone());
            message.usage_hash.clone_from(&event.usage_hash);
        } else if usage.total_tokens() <= event_total(event) {
            return true;
        }
        event.input_tokens = u64::from(usage.input_tokens);
        event.output_tokens = u64::from(usage.output_tokens);
        event.cache_read_input_tokens = u64::from(usage.cache_read_input_tokens);
        event.cache_creation_input_tokens = u64::from(usage.cache_creation_input_tokens);
        true
    }

    pub(crate) fn record_call(
        &mut self,
        msg: &Value,
        timestamp: Option<&str>,
        recorded: Option<&TokenUsage>,
        target: Option<usize>,
    ) {
        if let Some(model) = msg["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            self.active_model = Some(model.to_owned());
        }
        let Some(totals) = call_totals(&msg["usage"], recorded) else {
            return;
        };
        let id = msg["id"].as_str().filter(|id| !id.is_empty());
        if let Some(id) = id {
            self.calls.insert(
                id.to_owned(),
                ClosedCall {
                    event: self.events.len(),
                    message: target,
                },
            );
        }
        self.events.push(event(
            timestamp,
            self.active_model.clone(),
            id.map(str::to_owned),
            totals,
        ));
    }

    /// Qoder reports cache-inclusive input only on compaction boundaries.
    pub(crate) fn record_compaction(
        &mut self,
        entry: &Value,
        timestamp: Option<&str>,
        measured: Option<TokenUsage>,
        warnings: &mut u32,
    ) {
        let Some(mut totals) = call_totals(&entry["compactUsage"], measured.as_ref()) else {
            log::warn!("Qoder compactUsage carries no token counts");
            *warnings = warnings.saturating_add(1);
            return;
        };
        let key = entry["uuid"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| format!("compact:{id}"));
        let total = totals.input_tokens + totals.output_tokens;
        totals.input_tokens = totals
            .input_tokens
            .saturating_sub(totals.cache_read_tokens)
            .saturating_sub(totals.cache_write_tokens);
        if let Some(id) = &key {
            if let Some(&index) = self.compactions.get(id) {
                let previous = &mut self.events[index];
                if total > event_total(previous) {
                    previous.input_tokens = totals.input_tokens;
                    previous.output_tokens = totals.output_tokens;
                    previous.cache_read_input_tokens = totals.cache_read_tokens;
                    previous.cache_creation_input_tokens = totals.cache_write_tokens;
                }
                return;
            }
            self.compactions.insert(id.clone(), self.events.len());
        }
        let model = entry["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .or_else(|| self.active_model.clone());
        if model.is_none() {
            log::warn!("Qoder compact usage has no model");
            *warnings = warnings.saturating_add(1);
        }
        if timestamp.is_none_or(str::is_empty) {
            log::warn!("Qoder compact usage has no timestamp");
            *warnings = warnings.saturating_add(1);
        }
        self.events.push(event(timestamp, model, key, totals));
    }
}

fn event_total(event: &UsageEvent) -> u64 {
    event.input_tokens
        + event.output_tokens
        + event.cache_read_input_tokens
        + event.cache_creation_input_tokens
}

fn event(
    timestamp: Option<&str>,
    model: Option<String>,
    usage_hash: Option<String>,
    totals: TokenTotals,
) -> UsageEvent {
    UsageEvent {
        codex_service_tier: None,
        timestamp: timestamp.unwrap_or_default().to_owned(),
        model: model.unwrap_or_default(),
        turn_count: 1,
        input_tokens: totals.input_tokens,
        output_tokens: totals.output_tokens,
        cache_read_input_tokens: totals.cache_read_tokens,
        cache_creation_input_tokens: totals.cache_write_tokens,
        usage_hash,
        cost_usd: None,
        cost_is_estimate: false,
    }
}
