//! History and the stash keep images and videos as files, never as bytes (`persistablePrompt`, `prunePromptMedia` of
//! `packages/tui/src/prompt/history.tsx`). Everything here touches the disk; run it on a worker.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use opencode_local::jsonl::server_file;
use serde_json::Value;

/// `promptMediaDirectory`: where history and the stash keep the images and videos they were given as bytes.
pub fn prompt_media_directory(state: &Path) -> PathBuf {
    state.join("prompt-media")
}

/// `promptServer`: the identity history and the stash record a server's files under: its URL's origin.
pub fn prompt_server(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// `persistablePrompt`: history and the stash never keep an image's or a video's bytes. One keeps its local file as a
/// `file://` uri, and one without a file gets one under `state` now. A server's own file keeps the server it came
/// from, `server` unless it was recalled from another. Writes the media files; run it off the UI thread.
pub fn persistable(prompt: &Value, state: &Path, server: &str) -> Value {
    let mut prompt = prompt.clone();
    let directory = prompt_media_directory(state);
    let Some(files) = prompt.get_mut("files").and_then(Value::as_array_mut) else { return prompt };
    for file in files.iter_mut() {
        if server_file(file) == Some(true) {
            if file.get("server").is_none_or(Value::is_null) {
                file["server"] = Value::String(server.to_owned());
            }
            continue;
        }
        let Some(uri) = file.get("uri").and_then(Value::as_str) else { continue };
        let Some((mime, base64)) = media_data(uri) else { continue };
        // A kept file pruned since the bytes were read back is written again from them.
        let gone = |path: &str| Path::new(path).parent() == Some(directory.as_path()) && !Path::new(path).exists();
        let local = match file.get("path") {
            Some(Value::String(path)) if !gone(path) => Some(path.clone()),
            Some(Value::String(_) | Value::Null) | None => write_media(&directory, base64, mime),
            Some(_) => continue,
        };
        let Some(local) = local.filter(|local| !local.is_empty()) else { continue };
        // `pathToFileURL` resolves first, so on Windows a rooted path without a drive takes the working directory's.
        let Ok(url) = std::path::absolute(&local).map_err(drop).and_then(url::Url::from_file_path) else { continue };
        file["uri"] = Value::String(url.into());
        file["path"] = Value::String(local);
    }
    prompt
}

/// The type and base64 of a `data:video/...;base64,` or `data:image/...;base64,` URI.
fn media_data(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("data:video/").or_else(|| uri.strip_prefix("data:image/"))?;
    let end = rest.find([';', ','])?;
    let payload = rest[end..].strip_prefix(";base64,")?;
    Some((&uri["data:".len().."data:video/".len() + end], payload))
}

/// `keptVideoExtension`: the extension a kept image's or video's file is named with, from which its type is read back.
pub fn kept_video_extension(mime: &str) -> String {
    let mime = mime.to_lowercase();
    let known = [
        (".avif", "image/avif"),
        (".gif", "image/gif"),
        (".jpeg", "image/jpeg"),
        (".m4v", "video/x-m4v"),
        (".mov", "video/quicktime"),
        (".mp4", "video/mp4"),
        (".png", "image/png"),
        (".svg", "image/svg+xml"),
        (".webp", "image/webp"),
    ];
    match known.iter().find(|(_, known)| *known == mime) {
        Some((extension, _)) => (*extension).to_owned(),
        None => {
            let kind = mime.split_once('/').map_or(mime.as_str(), |(_, kind)| kind);
            format!(
                ".{}",
                kind.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-')).collect::<String>()
            )
        }
    }
}

/// Named for its content and written once; a file that cannot be written keeps its bytes rather than being dropped.
fn write_media(directory: &Path, base64: &str, mime: &str) -> Option<String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(base64.trim()).ok()?;
    let file = directory.join(format!("{}{}", opencode_util::hash::sha256_hex(&bytes), kept_video_extension(mime)));
    if file.exists() {
        touch(&file);
        return Some(file.to_string_lossy().into_owned());
    }
    let temporary = directory.join(format!("{}.{}.tmp", file.file_name()?.to_string_lossy(), opencode_local::id::v4()));
    let written = fs::create_dir_all(directory)
        .and_then(|()| fs::write(&temporary, &bytes))
        .and_then(|()| fs::rename(&temporary, &file));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return None;
    }
    Some(file.to_string_lossy().into_owned())
}

/// `keepPromptMedia`: restarts the grace window of each kept file `prompt` names, for a prompt put back in the
/// composer: the entry it came from may have been the last to name them.
pub fn keep(prompt: &Value, state: &Path) {
    let directory = prompt_media_directory(state);
    let files = prompt["files"].as_array().map(Vec::as_slice).unwrap_or_default();
    for path in files.iter().filter_map(|file| file["path"].as_str()).map(Path::new) {
        if path.parent() == Some(directory.as_path()) {
            touch(path);
        }
    }
}

fn touch(path: &Path) {
    let _ = fs::File::options().write(true).open(path).and_then(|file| file.set_modified(std::time::SystemTime::now()));
}

/// Long enough for a draft in another window to reach history or the stash. Reusing a kept video restarts it.
const PROMPT_MEDIA_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// `prunePromptMedia`: deletes the kept media no history or stash entry names. A file is named for its content, so
/// its name in either file's text is a reference. A file written within the grace window may belong to another
/// window's draft and stays, and nothing is deleted when either file cannot be read.
pub fn prune_prompt_media(state: &Path, now: std::time::SystemTime) {
    let directory = prompt_media_directory(state);
    let Ok(entries) = fs::read_dir(&directory) else { return };
    let names: Vec<_> = entries.flatten().collect();
    if names.is_empty() {
        return;
    }
    let read = |name: &str| match fs::read_to_string(state.join(name)) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    };
    let (Some(history), Some(stash)) = (read("prompt-history.jsonl"), read("prompt-stash.jsonl")) else { return };
    for entry in names {
        let name = entry.file_name().to_string_lossy().into_owned();
        if history.contains(&name) || stash.contains(&name) {
            continue;
        }
        let Ok(info) = entry.metadata() else { continue };
        let old = info
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= PROMPT_MEDIA_GRACE);
        if info.is_file() && old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Kept files a submit cannot send: a `file://` file with a local path that was not read again, or, on a remote server,
/// one history recorded from another server. They are left out, and named.
/// Without rich media `server` is `None`, and a recalled server file is sent as it is.
pub fn sendable(entry: &Value, local: bool, server: Option<&str>) -> (Value, Vec<String>) {
    let mut entry = entry.clone();
    let mut left = Vec::new();
    if let Some(files) = entry.get_mut("files").and_then(Value::as_array_mut) {
        files.retain(|file| {
            let uri = file["uri"].as_str().unwrap_or_default();
            let path = file["path"].as_str().filter(|path| !path.is_empty());
            let foreign =
                !local && server.is_some_and(|server| file["server"].as_str().is_some_and(|origin| origin != server));
            if !uri.starts_with("file:") || !(path.is_some() || foreign) {
                return true;
            }
            let base = |text: &str| Path::new(text).file_name().map(|name| name.to_string_lossy().into_owned());
            let name = file["name"].as_str().map(str::to_owned).or_else(|| base(path.unwrap_or(uri)));
            left.push(name.unwrap_or_else(|| uri.to_owned()));
            false
        });
    }
    (entry, left)
}

/// `readKeptAttachments`: the bytes of each kept `file://` file with a local path, as `data:` URIs by index; the
/// files that cannot be read within the attachment limit are left out.
pub fn read_kept(prompt: &Value) -> Vec<(usize, String, String)> {
    use base64::Engine;
    prompt["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .filter_map(|(index, file)| {
            let uri = file["uri"].as_str().filter(|uri| uri.starts_with("file:"))?;
            let path = file["path"].as_str().filter(|path| !path.is_empty())?;
            let limit = opencode_tui_ui::prompt_input::attach::MAX_LOCAL_ATTACHMENT_BYTES;
            let info = fs::metadata(path).ok().filter(|info| info.is_file() && info.len() <= limit)?;
            let bytes = fs::read(path).ok().filter(|bytes| bytes.len() as u64 == info.len())?;
            let extension =
                Path::new(path).extension().map(|ext| ext.to_string_lossy().to_lowercase()).unwrap_or_default();
            // The file's type when it is an image's or a video's, else a video type named for its extension.
            let typed = opencode_util::mime::mime_type(path);
            let media = typed.starts_with("video/") || typed.starts_with("image/");
            let mime = if media { typed.to_owned() } else { format!("video/{extension}") };
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            Some((index, uri.to_owned(), format!("data:{mime};base64,{data}")))
        })
        .collect()
}

/// Puts what [`read_kept`] read into `prompt`, in each file that still has the uri it was read for; whether any.
pub fn put_kept(prompt: &mut Value, read: Vec<(usize, String, String)>) -> bool {
    let mut changed = false;
    for (index, uri, data) in read {
        let file = prompt.get_mut("files").and_then(Value::as_array_mut).and_then(|files| files.get_mut(index));
        if let Some(file) = file.filter(|file| file["uri"].as_str() == Some(uri.as_str())) {
            file["uri"] = Value::String(data);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// A pasted image goes to history as its file and reads back; once pruned, a submit leaves it out by name.
    #[test]
    fn a_kept_image_reads_back_until_its_file_is_gone() {
        let state = opencode_util::temp::tempdir().unwrap();
        let prompt =
            json!({"text": "x", "pasted": [], "files": [{"uri": "data:image/png;base64,iVBO", "name": "a.png"}]});
        let kept = super::persistable(&prompt, state.path(), "");
        assert!(kept["files"][0]["uri"].as_str().unwrap().starts_with("file:"));
        assert_eq!(super::read_kept(&kept)[0].2, "data:image/png;base64,iVBO");
        std::fs::remove_file(kept["files"][0]["path"].as_str().unwrap()).unwrap();
        assert!(super::read_kept(&kept).is_empty());
        assert_eq!(super::sendable(&kept, true, None).1, ["a.png"]);
    }

    /// A read that lands after its prompt left the composer finds no file to put its bytes in.
    #[test]
    fn a_kept_read_after_its_prompt_left_changes_nothing() {
        let mut cleared = json!({ "text": "", "files": [] });
        let read = vec![(0, "file:///s/a.png".to_owned(), "data:image/png;base64,iVBO".to_owned())];
        assert!(!super::put_kept(&mut cleared, read));
    }
}
