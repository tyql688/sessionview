//! Shared formatting helpers for the markdown exporter.

/// Format an epoch-seconds timestamp as local `YYYY-MM-DD HH:MM`,
/// returning `fallback` when the epoch is out of range.
pub(super) fn format_epoch(epoch: i64, fallback: &str) -> String {
    chrono::DateTime::from_timestamp(epoch, 0).map_or_else(
        || fallback.to_string(),
        |d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

/// Compact token count: `1.2M` / `3.4k` / `512`.
pub(super) fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
