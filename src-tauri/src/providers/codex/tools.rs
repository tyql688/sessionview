use serde_json::Value;

use crate::provider::util::{ContentPartsRender, RenderedToolOutput, render_content_parts};

// Provider-agnostic marker helpers — see `services::image_markers`.
pub(crate) use crate::services::image_markers::{
    extract_image_source_segments, is_image_placeholder,
};

pub(crate) fn render_tool_output(output: Option<&Value>) -> RenderedToolOutput {
    match output {
        Some(Value::String(text)) => RenderedToolOutput::rendered(extract_tool_output(text)),
        Some(Value::Array(parts)) => match render_content_parts(parts) {
            ContentPartsRender::Rendered(text) => {
                RenderedToolOutput::rendered(omit_base64_image_sources(&text))
            }
            ContentPartsRender::Empty => RenderedToolOutput::rendered(String::new()),
            ContentPartsRender::Unsupported => {
                RenderedToolOutput::raw(Value::Array(parts.clone()).to_string())
            }
        },
        Some(value) => RenderedToolOutput::raw(value.to_string()),
        None => RenderedToolOutput::rendered(String::new()),
    }
}

pub(crate) fn extract_codex_content(payload: &Value) -> String {
    match payload.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => extract_codex_array_content(arr, image_source_marker),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
        None => {
            // Also check for direct "output" field (function_call_output)
            payload
                .get("output")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        }
    }
}

pub(super) fn extract_codex_array_content(
    arr: &[Value],
    mut image: impl FnMut(&str) -> String,
) -> String {
    let mut parts = Vec::new();

    for item in arr {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");

        match item_type {
            "input_image" => {
                if let Some(image_url) = item.get("image_url").and_then(|v| v.as_str()) {
                    parts.push(image(image_url));
                }
            }
            _ => {
                let Some(text) = extract_codex_text(item) else {
                    continue;
                };

                if is_codex_image_wrapper(text) {
                    continue;
                }

                parts.push(text.to_string());
            }
        }
    }

    parts.join("\n")
}

pub(crate) fn extract_codex_text(item: &Value) -> Option<&str> {
    item.get("text")
        .or_else(|| item.get("output_text"))
        .or_else(|| item.get("input_text"))
        .and_then(|t| t.as_str())
}

pub(crate) fn is_codex_image_wrapper(text: &str) -> bool {
    let trimmed = text.trim();
    (trimmed.starts_with("<image name=") && trimmed.ends_with('>')) || trimmed == "</image>"
}

/// Extract readable text from Codex tool output.
/// Handles: plain text, JSON `{"output":"..."}`, JSON array `[{"type":"text","text":"..."}]`.
pub(crate) fn extract_tool_output(raw: &str) -> String {
    let trimmed = raw.trim();
    // Try JSON object with "output" field (custom_tool_call_output)
    if trimmed.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
        && v.get("metadata").is_some_and(Value::is_object)
        && let Some(out) = v.get("output").and_then(|o| o.as_str())
    {
        return omit_base64_image_sources(out);
    }
    // Try JSON array of text parts (MCP tool output)
    if trimmed.starts_with('[')
        && let Ok(arr) = serde_json::from_str::<Vec<Value>>(trimmed)
    {
        match render_content_parts(&arr) {
            ContentPartsRender::Rendered(text) => return omit_base64_image_sources(&text),
            ContentPartsRender::Empty => return String::new(),
            ContentPartsRender::Unsupported => {}
        }
    }
    omit_base64_image_sources(raw)
}

pub(crate) fn strip_inline_image_sources(text: &str) -> String {
    if !text.contains("[Image: source:") {
        return text.to_string();
    }

    text.lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("[Image: source:") {
                "[Image]".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn omit_base64_image_sources(text: &str) -> String {
    if !text.contains(";base64,") {
        return text.to_string();
    }

    let mut result = String::new();
    let mut remaining = text;
    while let Some(start) = remaining.find("[Image: source: data:image/") {
        result.push_str(&remaining[..start]);
        let image_marker = &remaining[start..];
        let Some(end) = image_marker.find(']') else {
            result.push_str("[Image]");
            return result;
        };
        result.push_str("[Image]");
        remaining = &image_marker[end + 1..];
    }
    result.push_str(remaining);

    if result.contains(";base64,") && is_base64_image_url(result.trim()) {
        "[Image]".to_string()
    } else {
        result
    }
}

fn is_base64_image_url(value: &str) -> bool {
    value.starts_with("data:image/") && value.contains(";base64,")
}

/// Completed user items retain local attachment paths and byte-range placeholders in each text block.
pub(super) fn completed_user_content(
    item: &Value,
    mirrored_images: &[String],
    embedded: &mut crate::provider::EmbeddedImages,
) -> Option<String> {
    let parts = item.get("content")?.as_array()?;
    let mut images = Vec::new();
    for part in parts {
        match part["type"].as_str() {
            Some("local_image") => {
                let Some(path) = part["path"].as_str() else {
                    continue;
                };
                images.push(local_image_marker(
                    path,
                    mirrored_images.get(images.len()),
                    embedded,
                ));
            }
            Some("image") => {
                if let Some(url) = part["url"].as_str() {
                    images.push(embedded.image_marker(url));
                }
            }
            _ => {}
        }
    }
    images.extend(mirrored_images.iter().skip(images.len()).cloned());
    let mut used = 0;
    let mut text = Vec::new();
    for part in parts {
        if let Some(value) = part.get("text").and_then(Value::as_str) {
            let (rendered, count) = merge_text_elements_with_image_segments(
                value,
                part["text_elements"].as_array(),
                &images[used..],
            );
            used += count;
            text.push(rendered);
        }
    }
    let mut rendered = text.join("\n");
    append_image_segments(&mut rendered, &images[used..]);
    (!rendered.trim().is_empty()).then_some(rendered)
}

pub(crate) fn build_codex_user_message(
    payload: &Value,
    response_image_segments: &[String],
    embedded: &mut crate::provider::EmbeddedImages,
) -> String {
    let message = payload
        .get("message")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let mut preferred_image_segments: Vec<_> = payload
        .get("local_images")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .enumerate()
        .map(|(index, path)| {
            let mirror = response_image_segments.get(index);
            match mirror {
                Some(marker)
                    if !is_image_placeholder(marker) && !embedded.contains_marker(marker) =>
                {
                    marker.clone()
                }
                _ => local_image_marker(path, mirror, embedded),
            }
        })
        .collect();
    preferred_image_segments.extend(
        response_image_segments
            .iter()
            .skip(preferred_image_segments.len())
            .cloned(),
    );

    let text_elements = payload.get("text_elements").and_then(|v| v.as_array());
    let (mut merged_text, used_inline_images) =
        merge_text_elements_with_image_segments(message, text_elements, &preferred_image_segments);

    let remote_image_segments: Vec<String> = payload
        .get("images")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .map(|url| embedded.image_marker(url))
        .collect();

    append_image_segments(&mut merged_text, &remote_image_segments);
    append_image_segments(
        &mut merged_text,
        &preferred_image_segments[used_inline_images..],
    );

    merged_text
}

fn image_source_marker(source: &str) -> String {
    format!("[Image: source: {source}]")
}

fn local_image_marker(
    path: &str,
    mirror: Option<&String>,
    embedded: &crate::provider::EmbeddedImages,
) -> String {
    if let Some(marker) = mirror.filter(|m| embedded.contains_marker(m))
        && !(std::path::Path::new(path).is_file() && std::fs::File::open(path).is_ok())
    {
        return marker.clone();
    }
    image_source_marker(path)
}

fn append_image_segments(content: &mut String, segments: &[String]) {
    for segment in segments {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(segment);
    }
}

fn merge_text_elements_with_image_segments(
    text: &str,
    text_elements: Option<&Vec<Value>>,
    image_segments: &[String],
) -> (String, usize) {
    let Some(text_elements) = text_elements else {
        return (text.to_string(), 0);
    };

    let mut ranges: Vec<(usize, usize, Option<&str>)> = text_elements
        .iter()
        .filter_map(|element| {
            let start = element
                .get("byte_range")
                .and_then(|range| range.get("start"))
                .and_then(|value| value.as_u64())? as usize;
            let end = element
                .get("byte_range")
                .and_then(|range| range.get("end"))
                .and_then(|value| value.as_u64())? as usize;
            let placeholder = element.get("placeholder").and_then(|value| value.as_str());
            Some((start, end, placeholder))
        })
        .collect();

    ranges.sort_by_key(|(start, _, _)| *start);

    let mut merged = String::new();
    let mut last_index = 0usize;
    let mut source_index = 0usize;

    for (start, end, placeholder) in ranges {
        if start > end
            || end > text.len()
            || start < last_index
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            continue;
        }

        merged.push_str(&text[last_index..start]);
        let original = &text[start..end];
        let element_text = placeholder.unwrap_or(original);

        if source_index < image_segments.len() && is_image_placeholder(element_text) {
            merged.push_str(&image_segments[source_index]);
            source_index += 1;
        } else {
            merged.push_str(original);
        }

        last_index = end;
    }

    merged.push_str(&text[last_index..]);
    (merged, source_index)
}
