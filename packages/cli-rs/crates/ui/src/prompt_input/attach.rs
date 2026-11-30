//! Converts pasted or dropped images and documents to prompt attachments.

use std::path::Path;

use base64::Engine;
use serde_json::{Value, json};

/// Bounds filesystem work per paste; the byte budget also bounds the staged data.
const MAX_PASTED_FILEPATHS: usize = 32;
pub const MAX_LOCAL_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
/// Core sends a video only up to 18 MiB of base64, 13.5 MiB of file. A larger clip would be attached and stored, then
/// dropped on the first model turn.
pub const MAX_LOCAL_VIDEO_BYTES: u64 = 18 * 1024 * 1024 * 3 / 4;

/// A pasted file, ready to become a prompt part.
#[derive(Clone, Debug, PartialEq)]
pub enum Resolved {
    /// An SVG: its text is pasted as `[SVG: name]`.
    Text { content: String, filename: String },
    /// An image, PDF or video as a `data:` URI, with the absolute path it came from.
    File { uri: String, filename: String, path: String },
}

/// Whether `text` names files [`resolve`] could attach: one path with an attachable extension, or several
/// that all have one; with `video`, videos too. Reads nothing.
pub fn may_attach(text: &str, windows: bool, video: bool) -> bool {
    let pasted = text.trim();
    let filepath = normalize_pasted_filepath(pasted, windows);
    if is_web_url(&filepath) {
        return false;
    }
    let attachable = |path: &str| mime(path).is_some() || (video && video_mime(path).is_some());
    if attachable(&filepath) {
        return true;
    }
    let paths = parse_pasted_filepaths(pasted, windows);
    paths.len() > 1 && paths.iter().all(|path| attachable(path))
}

/// `resolvePastedAttachments`: the files `text` names, or `None` when it is not a paste of attachable files.
/// Several paths attach only when every one of them reads, within one shared byte budget. With `video`, videos
/// attach too.
pub fn resolve(text: &str, windows: bool, video: bool) -> Option<Vec<Resolved>> {
    let pasted = text.trim();
    let filepath = normalize_pasted_filepath(pasted, windows);
    if is_web_url(&filepath) {
        return None;
    }
    let read_local_attachment = |path: &str, max: u64| read_pasted(path, max, video);
    let attachments = match read_local_attachment(&filepath, MAX_LOCAL_ATTACHMENT_BYTES) {
        Some(attachment) => vec![(filepath, attachment)],
        None => {
            let paths = parse_pasted_filepaths(pasted, windows);
            if paths.len() <= 1 {
                return None;
            }
            let mut remaining = MAX_LOCAL_ATTACHMENT_BYTES;
            let mut attachments = Vec::new();
            for path in paths {
                let next = read_local_attachment(&path, remaining)?;
                remaining -= next.len() as u64;
                attachments.push((path, next));
            }
            attachments
        }
    };
    Some(
        attachments
            .into_iter()
            .map(|(filepath, attachment)| {
                let filename = Path::new(&filepath)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let absolute = std::path::absolute(&filepath)
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| filepath.clone());
                match attachment {
                    Local::Text(content) => Resolved::Text { content, filename },
                    Local::Binary(mime, content) => Resolved::File {
                        uri: format!(
                            "data:{mime};base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(content)
                        ),
                        filename,
                        path: absolute,
                    },
                }
            })
            .collect(),
    )
}

/// The bytes of a `data:` URI.
pub fn data_uri(uri: &str) -> Option<Vec<u8>> {
    let (meta, payload) = uri.strip_prefix("data:")?.split_once(',')?;
    if !meta.ends_with(";base64") {
        return Some(payload.as_bytes().to_vec());
    }
    base64::engine::general_purpose::STANDARD.decode(payload.trim()).ok()
}

/// `promptFilesForServer`: the files a submit sends. The captured bytes go either way, since a server may not
/// reach the source file; a local server also gets the file's URL.
/// A file under `kept` is the TUI's own copy of a restored video, not a source, so it goes without one. The `server`
/// history records stays in the TUI.
pub fn files_for_server(entry: &Value, local: bool, kept: Option<&Path>) -> Value {
    let Some(files) = entry.get("files").and_then(Value::as_array) else {
        return entry.get("files").cloned().unwrap_or(Value::Null);
    };
    Value::Array(
        files
            .iter()
            .map(|file| {
                let mut file = file.clone();
                if let Some(file) = file.as_object_mut() {
                    file.shift_remove("server");
                }
                let path = file
                    .as_object_mut()
                    .and_then(|file| file.shift_remove("path"))
                    .and_then(|path| path.as_str().map(str::to_owned))
                    .filter(|path| kept.is_none_or(|kept| Path::new(path).parent() != Some(kept)));
                // `pathToFileURL` resolves first, so on Windows a rooted path without a drive takes the working
                // directory's.
                if let Some(path) = path.filter(|_| local)
                    && let Ok(url) = std::path::absolute(&path).map_err(drop).and_then(url::Url::from_file_path)
                {
                    file["source"] = json!({ "type": "uri", "uri": url.as_str() });
                }
                file
            })
            .collect(),
    )
}

/// `promptAttachmentLabel`: an image already attached with the same URI and metadata keeps its label;
/// otherwise the next `[Image N]` or `[PDF N]`.
pub fn label(files: &[Value], uri: &str, name: Option<&str>) -> Result<String, String> {
    let video = uri.starts_with("file:") && !uri.contains(['\n', '\r']) && {
        let lower = uri.to_ascii_lowercase();
        [".mp4", ".mov", ".m4v"].iter().any(|extension| lower.ends_with(extension))
    };
    let kind = if uri.starts_with("data:image/") {
        "Image"
    } else if uri.starts_with("data:application/pdf;") {
        "PDF"
    } else if uri.starts_with("data:video/") || video {
        // A pasted local video stays a file until the prompt is sent.
        "Video"
    } else {
        return Err(format!("Unsupported inline attachment: {uri}"));
    };
    let metadata =
        |file: &Value| (file["name"].as_str().map(str::to_owned), file["description"].as_str().map(str::to_owned));
    let wanted = (name.map(str::to_owned), None);
    if kind == "Image"
        && let Some(existing) = files
            .iter()
            .filter(|file| file["uri"] == uri && metadata(file) == wanted)
            .find_map(|file| file["mention"]["text"].as_str().filter(|text| !text.is_empty()))
    {
        return Ok(existing.to_owned());
    }
    let prefix = format!("[{kind} ");
    let count = files
        .iter()
        .filter_map(|file| {
            let text = file["mention"]["text"].as_str()?;
            let digits = text.strip_prefix(&prefix)?.strip_suffix(']')?;
            (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| digits.parse::<u64>().ok())
                .flatten()
        })
        .max()
        .unwrap_or(0);
    Ok(format!("[{kind} {}]", count + 1))
}

/// The prompt's inline images, each image pasted twice under one label shown once (`deduplicatePromptImages`,
/// then the `data:image/` filter of `imageAttachments`): `(uri, mention text)`.
pub fn images(prompt: &Value) -> Vec<(String, Option<String>)> {
    let files = prompt["files"].as_array().cloned().unwrap_or_default();
    let mut seen = Vec::new();
    files
        .iter()
        .filter(|file| {
            let uri = file["uri"].as_str().unwrap_or_default();
            let mention = file["mention"]["text"].as_str().filter(|text| !text.is_empty());
            let Some(mention) = mention.filter(|_| files.len() >= 2 && uri.starts_with("data:image/")) else {
                return true;
            };
            let key = (file["name"].clone(), file["description"].clone(), mention.to_owned(), uri.to_owned());
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .filter_map(|file| {
            let uri = file["uri"].as_str()?;
            uri.starts_with("data:image/")
                .then(|| (uri.to_owned(), file["mention"]["text"].as_str().map(str::to_owned)))
        })
        .collect()
}

/// A file read for attaching.
enum Local {
    Text(String),
    Binary(&'static str, Vec<u8>),
}

impl Local {
    fn len(&self) -> usize {
        match self {
            Local::Text(content) => content.len(),
            Local::Binary(_, content) => content.len(),
        }
    }
}

/// `readPastedAttachment`: with `video`, a video up to [`MAX_LOCAL_VIDEO_BYTES`]; otherwise
/// [`read_local_attachment`]. The paste reads it on a worker, so typing does not wait for it (RM-prompt-video).
fn read_pasted(path: &str, max: u64, video: bool) -> Option<Local> {
    if !video || video_mime(path).is_none() {
        return read_local_attachment(path, max);
    }
    let bytes = read_bounded(path, max.min(MAX_LOCAL_VIDEO_BYTES))?;
    Some(Local::Binary(video_mime(path)?, bytes))
}

/// `oversizedPastedVideo`: the video that takes a paste of otherwise attachable files over the attachment limit, so
/// the paste stays text.
pub fn oversized_video(text: &str, windows: bool) -> Option<String> {
    let pasted = text.trim();
    for files in [vec![normalize_pasted_filepath(pasted, windows)], parse_pasted_filepaths(pasted, windows)] {
        let sizes: Option<Vec<u64>> = files
            .iter()
            .map(|file| {
                (mime(file).is_some() || video_mime(file).is_some()).then_some(())?;
                std::fs::metadata(file).ok().filter(std::fs::Metadata::is_file).map(|info| info.len())
            })
            .collect();
        let Some(sizes) = sizes.filter(|_| !files.is_empty()) else { continue };
        let mut total = 0;
        let over = files.iter().zip(&sizes).find(|(file, size)| {
            total += **size;
            total > MAX_LOCAL_ATTACHMENT_BYTES || (video_mime(file).is_some() && **size > MAX_LOCAL_VIDEO_BYTES)
        });
        return over.filter(|(file, _)| video_mime(file).is_some()).map(|(file, _)| file.clone());
    }
    None
}

/// The type of an attachable file by its extension: images, PDFs and videos.
pub fn mime_of(path: &str) -> Option<&'static str> {
    mime(path).or_else(|| video_mime(path))
}

/// The video types a prompt attaches by extension.
fn video_mime(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_string_lossy().to_lowercase();
    Some(match extension.as_str() {
        "m4v" => "video/x-m4v",
        "mov" => "video/quicktime",
        "mp4" => "video/mp4",
        _ => return None,
    })
}

/// `readLocalAttachment`: images and PDFs by extension, within `max` bytes; SVGs as text.
fn read_local_attachment(path: &str, max: u64) -> Option<Local> {
    let mime = mime(path)?;
    let bytes = read_bounded(path, max)?;
    if mime == "image/svg+xml" {
        let content = String::from_utf8_lossy(&bytes).into_owned();
        return (!content.is_empty() && content.len() as u64 <= max).then_some(Local::Text(content));
    }
    Some(Local::Binary(mime, bytes))
}

fn read_bounded(path: &str, max: u64) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > max {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

/// The attachable types by extension; anything else is `application/octet-stream`, which never attaches.
fn mime(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_string_lossy().to_lowercase();
    Some(match extension.as_str() {
        "avif" => "image/avif",
        "gif" => "image/gif",
        "jpeg" | "jpg" => "image/jpeg",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        _ => return None,
    })
}

fn is_web_url(path: &str) -> bool {
    path.starts_with("http://") || path.starts_with("https://")
}

/// `normalizePastedFilepath`: quotes trimmed, a `file://` URL decoded, and shell escapes undone.
pub fn normalize_pasted_filepath(value: &str, windows: bool) -> String {
    let raw = value.trim_matches(['\'', '"']);
    if let Some(path) = decode_file_url(raw, windows) {
        return path;
    }
    if windows {
        return raw.to_owned();
    }
    if let [drive, b':', b'\\' | b'/', ..] = raw.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        return format!("/mnt/{}/{}", char::from(drive.to_ascii_lowercase()), raw[3..].replace('\\', "/"));
    }
    // `raw.replace(/\\(.)/g, "$1")`: `.` stops at line terminators.
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\\'
            && let Some(&next) = chars.peek()
            && !matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}')
        {
            out.push(next);
            chars.next();
            continue;
        }
        out.push(character);
    }
    out
}

/// A local `file://` URL as a path; `None` for other hosts or encoded separators.
fn decode_file_url(value: &str, windows: bool) -> Option<String> {
    if !value.starts_with("file://") {
        return None;
    }
    let url = opencode_api_types::js::parse_url(value).ok()?;
    let encoded = url.path();
    let lower = encoded.to_ascii_lowercase();
    if lower.contains("%2f") || lower.contains("%5c") {
        return None;
    }
    let pathname = opencode_api_types::js::decode_component(encoded)?;
    let host = url.host_str().filter(|host| !host.is_empty());
    if !windows {
        if host.is_some_and(|host| host != "localhost") {
            return None;
        }
        return Some(pathname);
    }
    let drive = pathname.len() >= 3
        && pathname.as_bytes()[0] == b'/'
        && pathname.as_bytes()[1].is_ascii_alphabetic()
        && pathname.as_bytes()[2] == b':';
    let local = if drive { &pathname[1..] } else { &pathname[..] }.replace('/', "\\");
    match host.filter(|host| *host != "localhost") {
        Some(host) => Some(format!("\\\\{host}{local}")),
        None => Some(local),
    }
}

/// `parsePastedFilepaths`: whitespace-separated paths with shell quoting and escapes; comment lines of a
/// `file://` list skipped. Empty for an open quote or more than 32 paths.
pub fn parse_pasted_filepaths(value: &str, windows: bool) -> Vec<String> {
    let input = if value.contains("file://") {
        value
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        value.to_owned()
    };
    let mut result = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let push = |current: &mut String, result: &mut Vec<String>| {
        if current.is_empty() {
            return;
        }
        let path = std::mem::take(current);
        result.push(decode_file_url(&path, windows).unwrap_or(path));
    };
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        if let Some(open) = quote {
            if character == open {
                quote = None;
                continue;
            }
            if character == '\\' && !windows && open == '"' && chars.peek().is_some() {
                current.extend(chars.next());
                continue;
            }
            current.push(character);
            continue;
        }
        if character == '\'' || character == '"' {
            quote = Some(character);
            continue;
        }
        if character == '\\' && !windows && chars.peek().is_some() {
            current.extend(chars.next());
            continue;
        }
        if character.is_whitespace() {
            push(&mut current, &mut result);
            if result.len() > MAX_PASTED_FILEPATHS {
                return Vec::new();
            }
            continue;
        }
        current.push(character);
    }
    if quote.is_some() {
        return Vec::new();
    }
    push(&mut current, &mut result);
    if result.len() > MAX_PASTED_FILEPATHS {
        return Vec::new();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // Windows paste shapes, which no test on another system reaches: drive and UNC file URLs, and `\` as a separator.
    #[test]
    fn windows_pastes_normalize_and_split_as_typescript_does() {
        for (path, windows, expected) in [
            (r"C:\Users\me\a.png", false, "/mnt/c/Users/me/a.png"),
            (r#""D:/shots/one image.png""#, false, "/mnt/d/shots/one image.png"),
            (r"C:\Users\me\a.png", true, r"C:\Users\me\a.png"),
        ] {
            assert_eq!(normalize_pasted_filepath(path, windows), expected);
        }
        assert_eq!(normalize_pasted_filepath("file:///C:/Users/a.png", true), "C:\\Users\\a.png");
        assert_eq!(normalize_pasted_filepath("file://host/share/a.png", true), "\\\\host\\share\\a.png");
        assert_eq!(
            parse_pasted_filepaths("'C:\\a\\b c.png' C:\\d\\e.png \"C:\\f\\\"", true),
            ["C:\\a\\b c.png", "C:\\d\\e.png", "C:\\f\\"]
        );
    }

    #[test]
    fn a_pasted_list_holds_at_most_32_paths() {
        let paths = |count: usize| (0..count).map(|i| format!("/{i}.png")).collect::<Vec<_>>().join(" ");
        assert_eq!(parse_pasted_filepaths(&paths(32), false).len(), 32);
        assert!(parse_pasted_filepaths(&paths(33), false).is_empty());
    }

    // `pathToFileURL("/tmp/a b.png")` on Windows: the working directory's drive.
    #[cfg(windows)]
    #[test]
    fn a_rooted_path_takes_the_working_directorys_drive() {
        let entry = json!({ "files": [{ "uri": "data:image/png;base64,AA", "path": "/tmp/a b.png" }] });
        let uri = files_for_server(&entry, true, None)[0]["source"]["uri"].as_str().unwrap().to_owned();
        assert!(uri.starts_with("file:///") && uri.ends_with(":/tmp/a%20b.png"), "{uri}");
    }
}
