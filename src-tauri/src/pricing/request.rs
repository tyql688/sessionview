use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    ModelPricing, ModelsDevCost, RemoteModelPricing, base_cost, model_pricing_from_remote,
};
use crate::models::TokenTotals;

pub(crate) enum RequestBilling<'a> {
    Standard,
    Claude { one_hour_writes: u64 },
    Codex(Option<&'a str>),
}

/// Catalog rates are quoted in USD per million tokens.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct Rates {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
}

impl Rates {
    fn channels(&self) -> [Option<f64>; 4] {
        [self.input, self.output, self.cache_read, self.cache_write].map(|v| {
            v.filter(|p| p.is_finite() && *p >= 0.0)
                .map(|p| p / 1_000_000.0)
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct CatalogTier {
    #[serde(flatten)]
    rates: Rates,
    tier: serde_json::Value,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct ModeCost {
    #[serde(flatten)]
    rates: Rates,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tiers: Vec<CatalogTier>,
}

#[derive(Deserialize)]
struct Mode {
    cost: Option<ModeCost>,
    provider: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub(super) struct Experimental {
    #[serde(default)]
    modes: BTreeMap<String, Mode>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct RequestSchedule {
    contexts: Vec<CatalogTier>,
    services: BTreeMap<String, ModeCost>,
}

impl RequestSchedule {
    pub(super) fn from_model(
        cost: &ModelsDevCost,
        experimental: Option<&Experimental>,
    ) -> Option<Self> {
        let services: BTreeMap<_, _> = experimental
            .into_iter()
            .flat_map(|e| e.modes.values())
            .filter_map(|mode| {
                let tier = mode
                    .provider
                    .as_ref()?
                    .pointer("/body/service_tier")?
                    .as_str()?;
                Some((tier.to_owned(), mode.cost.clone()?))
            })
            .collect();
        (!cost.tiers.is_empty() || !services.is_empty()).then(|| Self {
            contexts: cost.tiers.clone(),
            services,
        })
    }
}

fn context_rates(tiers: &[CatalogTier], context: u64) -> [Option<f64>; 4] {
    tiers
        .iter()
        .filter_map(|tier| {
            let size = tier.tier.get("size")?.as_u64()?;
            (tier.tier["type"] == "context" && context > size).then_some((size, &tier.rates))
        })
        .max_by_key(|(size, _)| *size)
        .map_or([None; 4], |(_, rates)| rates.channels())
}

pub(super) fn estimate(
    row: &RemoteModelPricing,
    model: &str,
    tokens: TokenTotals,
    billing: RequestBilling<'_>,
) -> Option<f64> {
    let p = model_pricing_from_remote(row)?;
    let TokenTotals {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: read,
        cache_write_tokens: write,
    } = tokens;
    match billing {
        RequestBilling::Standard => Some(base_cost(p, input, output, read, write)),
        RequestBilling::Claude { one_hour_writes } => {
            let long = one_hour_writes.min(write);
            Some(base_cost(p, input, output, read, write - long) + long as f64 * p.input * 2.0)
        }
        RequestBilling::Codex(tier) => {
            if row.request_pricing.is_none()
                && tier.is_none()
                && !matches!(model, "gpt-6-astra" | "openai/gpt-6-astra")
            {
                return Some(base_cost(p, input, output, read, write));
            }
            let counts = [input, output, read, write];
            let rates = codex_rates(
                row.request_pricing.as_ref(),
                model,
                p,
                tier,
                input.saturating_add(read).saturating_add(write),
            )?;
            Some(
                counts
                    .into_iter()
                    .zip(rates)
                    .map(|(n, r)| n as f64 * r)
                    .sum(),
            )
        }
    }
}

fn codex_rates(
    schedule: Option<&RequestSchedule>,
    model: &str,
    p: ModelPricing,
    service: Option<&str>,
    context: u64,
) -> Option<[f64; 4]> {
    let base = [p.input, p.output, p.cache_read, p.cache_write];
    let Some(schedule) = schedule else {
        // The flat catalog also supports offline pricing of GPT-6 Astra requests.
        if matches!(model, "gpt-6-astra" | "openai/gpt-6-astra") {
            let speed = match service {
                None => 1.0,
                Some("priority") => 2.0,
                Some("flex") => 0.5,
                Some("ultrafast") => 6.0,
                _ => return None,
            };
            let context_factor = if context > 272_000 {
                [2.0, 1.5, 2.0, 2.0]
            } else {
                [1.0; 4]
            };
            return Some(std::array::from_fn(|i| base[i] * speed * context_factor[i]));
        }
        return service.is_none().then_some(base);
    };
    let long = context_rates(&schedule.contexts, context);
    let Some(name) = service else {
        return Some(std::array::from_fn(|i| long[i].unwrap_or(base[i])));
    };
    let mode = schedule.services.get(name)?;
    let speed = mode.rates.channels();
    let mode_long = context_rates(&mode.tiers, context);
    Some(std::array::from_fn(|i| {
        if let Some(rate) = mode_long[i] {
            return rate;
        }
        match (speed[i], long[i]) {
            (Some(rate), Some(long)) if base[i] > 0.0 => rate * long / base[i],
            (Some(rate), _) => rate,
            _ => long[i].unwrap_or(base[i]),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{parse_catalog, parse_models_dev};

    #[test]
    fn codex_uses_inclusive_input_and_prices_the_entire_request_at_its_recorded_tier() {
        let wire = r#"{"openai":{"models":{"sample":{"cost":{"input":10,"output":50,"cache_read":1,"tiers":[{"tier":{"type":"context","size":100},"input":20,"output":75,"cache_read":2}]},"experimental":{"modes":{"fast":{"provider":{"body":{"service_tier":"priority"}},"cost":{"input":20,"output":100,"cache_read":2}}}}}}}}"#;
        let catalog = parse_models_dev(wire).unwrap();
        let cached = parse_catalog(&serde_json::to_string(&catalog).unwrap()).unwrap();
        let row = &cached["sample"];
        for (input, tier, expected) in [
            (10, None, 1190.),
            (11, None, 1900.),
            (11, Some("priority"), 3800.),
        ] {
            let tokens = TokenTotals {
                input_tokens: input,
                cache_read_tokens: 90,
                output_tokens: 20,
                ..Default::default()
            };
            let actual = estimate(row, "sample", tokens, RequestBilling::Codex(tier)).unwrap();
            assert!((actual * 1_000_000. - expected).abs() < 1e-9);
        }
    }

    #[test]
    fn prices_both_claude_cache_lifetimes_without_changing_the_total() {
        let catalog = parse_catalog(r#"{"sample":{"input_cost_per_token":0.000004,"output_cost_per_token":0.00002,"cache_creation_input_token_cost":0.000005}}"#).unwrap();
        let tokens = TokenTotals {
            cache_write_tokens: 100,
            ..Default::default()
        };
        let cost = estimate(
            &catalog["sample"],
            "sample",
            tokens,
            RequestBilling::Claude {
                one_hour_writes: 40,
            },
        )
        .unwrap();
        assert!((cost - 0.00062).abs() < 1e-12);
    }
}
