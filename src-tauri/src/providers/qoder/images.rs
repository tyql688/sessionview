//! Qoder Desktop pairs temporary signed URLs with local sources. Human
//! messages list the attachments in block order. A Read result carries
//! the bytes for its single image in the enclosing toolUseResult.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::provider::EmbeddedImages;
use crate::services::image_cache::MAX_IMAGE_BYTES;

/// Move the bytes into the standard inline block before collecting tool metadata.
fn localize_read(entry: &mut Value) {
    let Some(data) = entry
        .pointer_mut("/toolUseResult/file")
        .and_then(Value::as_object_mut)
        .and_then(|file| file.remove("base64"))
    else {
        return;
    };
    let Some([result]) = entry
        .pointer_mut("/message/content")
        .and_then(Value::as_array_mut)
        .map(Vec::as_mut_slice)
    else {
        return;
    };
    if result["type"] != "tool_result" {
        return;
    }
    let Some(blocks) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    let mut images = blocks.iter_mut().filter(|b| b["type"] == "image");
    if let Some(block) = images.next()
        && images.next().is_none()
        && block["source"]["type"] == "url"
    {
        block["source"] = json!({"type": "base64"});
        block["source"]["data"] = data;
    }
}

pub(crate) fn localize(entry: &mut Value, transcript: &Path, images: &mut EmbeddedImages) {
    if entry["toolUseResult"]["type"] == "image" {
        return localize_read(entry);
    }
    if entry["origin"]["kind"] != "human" {
        return;
    }
    let Some(input) = entry["humanInput"]["text"].as_str() else {
        return;
    };
    let Some((text, blocks)) = entry["message"]["content"]
        .as_array()
        .and_then(|a| a.split_last())
    else {
        return;
    };
    if text["type"] != "text"
        || text["text"] != entry["humanInput"]["text"]
        || blocks.is_empty()
        || !blocks
            .iter()
            .all(|b| b["type"] == "image" && b["source"]["type"] == "url")
    {
        return;
    }
    let Some((prompt, files)) = attachment_list(input, transcript) else {
        return;
    };
    if files.len() != blocks.len() {
        log::warn!(
            "Qoder attachment count mismatch in '{}'",
            transcript.display()
        );
        return;
    }
    let mut parts = Vec::with_capacity(files.len() + 1);
    for file in files {
        let key = attachment_bytes(transcript, &file)
            .inspect_err(|error| {
                log::warn!(
                    "skipping Qoder attachment in '{}': {error}",
                    transcript.display()
                )
            })
            .ok()
            .and_then(|bytes| images.source_bytes(bytes));
        parts.push(key.map_or_else(|| "[Image]".to_owned(), |key| images.image_marker(&key)));
    }
    if !prompt.is_empty() {
        parts.push(prompt);
    }
    entry["message"]["content"] = Value::String(parts.join("\n"));
}

/// Qoder can include other files, folders and pasted text in the same turn.
/// Consume only references to this transcript's own image directory.
fn attachment_list(input: &str, transcript: &Path) -> Option<(String, Vec<PathBuf>)> {
    let config = super::config_for_source(transcript)?;
    let dir = Path::new("tmp")
        .join(transcript.parent()?.file_name()?)
        .join("images")
        .join(transcript.file_stem()?);
    let (prefix, suffix) = input.rsplit_once("附件引用：")?;
    let prompt = if prefix.is_empty() {
        ""
    } else {
        prefix
            .strip_suffix("\r\n\r\n")
            .or_else(|| prefix.strip_suffix("\n\n"))?
    };
    let rest = suffix
        .strip_prefix("\r\n")
        .or_else(|| suffix.strip_prefix('\n'))?;
    let absolute = config.join(&dir);
    let mut files = Vec::new();
    let mut kept = Vec::new();
    let mut lines = rest.lines().peekable();
    while let Some(line) =
        lines.next_if(|l| l.starts_with("- 文件：") || l.starts_with("- 文件夹："))
    {
        if let Some(name) = attachment_name(line, &absolute) {
            files.push(dir.join(name));
            continue;
        }
        kept.push(line);
    }
    if !kept.is_empty() {
        kept.insert(0, "附件引用：");
    }
    kept.extend(lines);
    let extra = kept.join("\n");
    let text = [prompt, extra.trim_start_matches('\n')]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Some((text, files))
}

fn attachment_name<'a>(line: &'a str, dir: &Path) -> Option<&'a str> {
    let path = line.strip_prefix("- 文件：")?;
    let raw = match path.rsplit_once("（原名：") {
        Some((file, label)) => {
            serde_json::from_str::<String>(label.strip_suffix('）')?).ok()?;
            file
        }
        None => path,
    };
    let name = raw.rsplit(['/', '\\']).next()?;
    if matches!(name, "" | "." | "..") || name.contains(':') {
        return None;
    }
    matches_file(raw, &dir.join(name)).then_some(name)
}

fn matches_file(recorded: &str, expected: &Path) -> bool {
    if Path::new(recorded) == expected {
        return true;
    }
    #[cfg(windows)]
    {
        use crate::services::path_norm::lossy_norm;
        lossy_norm(Path::new(recorded)).replace('/', "\\")
            == lossy_norm(expected).replace('/', "\\")
    }
    #[cfg(not(windows))]
    {
        // A Windows extra home indexed via WSL retains its drive-letter paths.
        let Some(mount) = expected.to_str().and_then(|p| p.strip_prefix("/mnt/")) else {
            return false;
        };
        let Some((drive, tail)) = mount.split_once('/') else {
            return false;
        };
        drive.len() == 1
            && drive.as_bytes()[0].is_ascii_alphabetic()
            && recorded
                .replace('\\', "/")
                .eq_ignore_ascii_case(&format!("{drive}:/{tail}"))
    }
}

fn attachment_bytes(transcript: &Path, relative: &Path) -> Result<Vec<u8>> {
    let config = super::config_for_source(transcript).context("missing config directory")?;
    let expected = config.canonicalize()?.join(relative);
    let canonical = expected.canonicalize()?;
    ensure!(canonical == expected, "redirected attachment");
    let metadata = canonical.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_IMAGE_BYTES,
        "invalid attachment"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(canonical)?
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use crate::models::MessageRole;
    use crate::provider::SessionProvider;
    use crate::providers::qoder::QoderProvider;
    use crate::services::session_view::build_session_turn_outline;

    use std::path::Path;

    #[test]
    fn original_names_and_crlf_keep_other_attachments_and_pasted_text() {
        let transcript = Path::new("/test/projects/demo/task.jsonl");
        let line = "- 文件：/test/tmp/demo/images/task/photo.png（原名：\"示例 图.png\"）";
        let input = format!("Prompt\r\n\r\n附件引用：\r\n{line}\r\n- 文件夹：/work\r\n\r\n<paste>");
        let (prompt, files) = super::attachment_list(&input, transcript).unwrap();
        assert_eq!(prompt, "Prompt\n\n附件引用：\n- 文件夹：/work\n\n<paste>");
        assert_eq!(files, [Path::new("tmp/demo/images/task/photo.png")]);
        let only = format!("附件引用：\n{line}");
        assert!(
            super::attachment_list(&only, transcript)
                .unwrap()
                .0
                .is_empty()
        );
    }

    #[test]
    fn attachment_must_belong_to_this_session() {
        let dir = Path::new("/test/tmp/demo/images/task");
        for path in [
            "/test/tmp/demo/images/other/image.png",
            "/test/tmp/demo/images/task/../image.png",
            "/test/tmp/demo/images/task/file:stream",
            "/other/image.png",
        ] {
            assert!(super::attachment_name(&format!("- 文件：{path}"), dir).is_none());
        }
    }

    #[test]
    fn windows_attachment_matches_its_own_home_and_drive() {
        #[cfg(not(windows))]
        let dir = Path::new("/mnt/d/Users/Example User/.qoder/tmp/demo/images/task");
        #[cfg(windows)]
        let dir = Path::new(r"\\?\D:\Users\Example User\.qoder\tmp\demo\images\task");
        let line = r"- 文件：D:\Users\Example User\.qoder\tmp\demo\images\task\file.png";
        assert_eq!(super::attachment_name(line, dir), Some("file.png"));
        assert!(super::attachment_name(&line.replace("D:", "C:"), dir).is_none());
        assert!(super::attachment_name(&line.replace("Example User", "Other"), dir).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn local_attachments_cannot_redirect_to_another_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.join("projects/demo/task.jsonl");
        let relative = Path::new("tmp/demo/images/task/file.png");
        let file = root.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let other = root.join("outside.png");
        std::fs::write(&other, b"private").unwrap();
        std::os::unix::fs::symlink(other, &file).unwrap();
        let err = super::attachment_bytes(&path, relative).unwrap_err();
        assert_eq!(err.to_string(), "redirected attachment");
    }

    #[test]
    #[ignore = "requires Qoder Desktop messages with local image attachments"]
    fn desktop_attachments_have_cached_bytes_and_readable_turn_previews() {
        let provider = QoderProvider::new().expect("Qoder home");
        let mut attachments = 0;
        for session in provider.scan_all().expect("scan_all") {
            let outline = build_session_turn_outline(&session.messages);
            for turn in outline.turns {
                let message = &session.messages[turn.message_index];
                assert_eq!(message.role, MessageRole::User);
                for marker in message
                    .content
                    .lines()
                    .take_while(|line| line.starts_with("[Image: source: sessionview-image:"))
                {
                    assert!(session.embedded_images.contains_marker(marker));
                    assert!(!turn.user_text.contains("sessionview-image:"));
                    assert!(!message.content.contains("https://statics.qoder.com/"));
                    attachments += 1;
                }
            }
        }
        assert!(attachments > 0, "no local Qoder image attachments checked");
    }
}
