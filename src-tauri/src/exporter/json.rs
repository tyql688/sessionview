use anyhow::Context;
use serde_json::Value;

use crate::models::SessionDetail;
use crate::provider::util::redact_home_paths;

fn redact_strings(value: &mut Value) {
    match value {
        Value::String(text) => redact_home_paths(text),
        Value::Array(items) => items.iter_mut().for_each(redact_strings),
        Value::Object(fields) => fields.values_mut().for_each(redact_strings),
        _ => {}
    }
}

pub(super) fn render(detail: &SessionDetail) -> anyhow::Result<String> {
    let mut value = serde_json::to_value(detail).context("failed to serialize session")?;
    redact_strings(&mut value);
    serde_json::to_string_pretty(&value).context("failed to format session JSON")
}
