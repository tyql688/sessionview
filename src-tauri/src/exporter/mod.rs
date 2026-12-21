mod format;
mod json;
pub mod markdown;

use crate::models::SessionDetail;

pub(crate) fn render(detail: &SessionDetail, format: &str) -> anyhow::Result<String> {
    match format {
        "json" => json::render(detail),
        "markdown" | "md" => Ok(markdown::render(detail)),
        _ => anyhow::bail!("unsupported export format: {format}"),
    }
}
