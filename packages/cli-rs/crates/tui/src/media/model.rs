//! The media model (`packages/tui/src/component/media/model.ts`): the images and videos a session shows, and how
//! the viewer names them.

use opencode_api::generated::{
    LocationRef, PromptFileAttachment, PromptFileSource, SessionMessageAssistantContentItem,
    SessionMessageAssistantTool, SessionMessageInfo, SessionMessageUser, ToolContent,
};
use opencode_ui::tool_info::tool_display_content;
use opencode_util::path::Flavor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    Other,
}

impl MediaKind {
    /// `KIND_NAMES`.
    fn name(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Other => "File",
        }
    }

    /// The kind as the tile label writes it: `image`, `video` or `other`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaItem {
    /// Stable for the same message and position, so a clicked item can be found again in a collected gallery.
    pub id: String,
    pub kind: MediaKind,
    pub mime: String,
    /// A `data:` URI, a `media:<hash>` ref, or a `file://` URL of a file on the server's machine.
    pub uri: String,
    pub name: Option<String>,
    /// An absolute path on this terminal's machine, such as a composer draft's file. Preferred when it exists.
    pub path: Option<String>,
    /// The `file://` URL of the file on the server's machine that a sent attachment's `uri` holds a copy of.
    pub source: Option<String>,
    /// The Location a `file://` uri lies in, so a remote server can still read it.
    pub location: Option<LocationRef>,
}

/// `MEDIA_EXTENSIONS`.
pub const MEDIA_EXTENSIONS: &[(&str, &str)] = &[
    (".gif", "image/gif"),
    (".jpeg", "image/jpeg"),
    (".jpg", "image/jpeg"),
    (".png", "image/png"),
    (".webp", "image/webp"),
    (".mp4", "video/mp4"),
    (".mov", "video/quicktime"),
    (".m4v", "video/x-m4v"),
];

/// The video types `<video>` opens: MP4, MOV and M4V.
const PLAYABLE: &[&str] = &["video/mp4", "video/quicktime", "video/x-m4v"];

/// `mediaMime`: the type of a name's extension, in the flavor of its paths.
pub fn media_mime(name: &str, flavor: Flavor) -> Option<&'static str> {
    let extension = extension(flavor.basename(name))?.to_lowercase();
    MEDIA_EXTENSIONS.iter().find(|(known, _)| *known == extension).map(|(_, mime)| *mime)
}

/// `path.extname`: from the last `.` of the base name that is not its first character.
fn extension(base: &str) -> Option<&str> {
    let dot = base.rfind('.').filter(|dot| *dot > 0)?;
    Some(&base[dot..])
}

/// `mediaKind`: the kind from the mime type, or from the name's extension when it is missing or generic.
pub fn media_kind(mime: &str, name: Option<&str>) -> MediaKind {
    let mime = mime.to_lowercase();
    if mime.starts_with("image/") {
        return MediaKind::Image;
    }
    if mime.starts_with("video/") {
        return MediaKind::Video;
    }
    if !mime.is_empty() && mime != "application/octet-stream" {
        return MediaKind::Other;
    }
    name.and_then(|name| media_mime(name, Flavor::NATIVE)).map_or(MediaKind::Other, |mime| media_kind(mime, None))
}

/// `isPlayableVideo`: whether `<video>` can open the container. The codec inside is only known once it opens.
pub fn is_playable_video(item: &MediaItem) -> bool {
    let named = item.path.as_deref().or(item.name.as_deref()).unwrap_or_default();
    item.kind == MediaKind::Video
        && [Some(item.mime.to_lowercase().as_str()), media_mime(named, Flavor::NATIVE)]
            .iter()
            .any(|mime| mime.is_some_and(|mime| PLAYABLE.contains(&mime)))
}

/// `collectSessionMedia` for one message: user attachments, tool file content, and the image of a finished image
/// generation notice. `location` is the session's; on a remote server, a generated image outside it is out of reach.
pub fn message_media(
    message: &SessionMessageInfo,
    location: Option<&LocationRef>,
    local_server: bool,
) -> Vec<MediaItem> {
    match message {
        SessionMessageInfo::User(user) => user_media(user),
        SessionMessageInfo::Assistant(assistant) => assistant
            .content
            .iter()
            .flat_map(|part| match part {
                SessionMessageAssistantContentItem::Tool(tool) => tool_media(&assistant.id.0, tool),
                _ => Vec::new(),
            })
            .collect(),
        SessionMessageInfo::Synthetic(synthetic) => generated(synthetic, location, local_server).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// A user message's attachments, each visible image once.
pub fn user_media(user: &SessionMessageUser) -> Vec<MediaItem> {
    let files = user.files.as_deref().unwrap_or_default();
    visible_files(files)
        .filter_map(|(index, file)| {
            let source = match &file.source {
                PromptFileSource::Uri(source) if has_file_scheme(&source.uri) => Some(source.uri.clone()),
                _ => None,
            };
            let uri = format!("data:{};base64,{}", file.mime, file.data.0);
            item(format!("{}:file:{index}", user.id.0), &file.mime, uri, file.name.clone(), source)
        })
        .collect()
}

/// The images and videos a tool call returned.
pub fn tool_media(message: &str, tool: &SessionMessageAssistantTool) -> Vec<MediaItem> {
    tool_display_content(&tool.state)
        .iter()
        .enumerate()
        .filter_map(|(index, content)| match content {
            // An emptied `data:` URI is a payload the store dropped while the transcript hid tool files.
            ToolContent::File(file)
                if (file.uri.starts_with("data:") && !file.uri.ends_with(',')) || media_hash(&file.uri).is_some() =>
            {
                let id = format!("{message}:tool:{}:{index}", tool.id);
                item(id, &file.mime, file.uri.clone(), file.name.clone().flatten(), None)
            }
            _ => None,
        })
        .collect()
}

fn generated(
    message: &opencode_api::generated::SessionMessageSynthetic,
    location: Option<&LocationRef>,
    local_server: bool,
) -> Option<MediaItem> {
    let metadata = message.metadata.as_ref()?;
    if metadata.get("source")?.as_str()? != "experimental_image_generate"
        || metadata.get("state")?.as_str()? != "completed"
    {
        return None;
    }
    // The metadata's path lacks the extension; the notice names the saved file, a POSIX or Windows server path.
    let file = saved_image(&message.text)?;
    let flavor = Flavor::of(file);
    if !(file.starts_with('/') || flavor == Flavor::Windows && !file.starts_with("\\\\")) {
        return None;
    }
    if !local_server && location.is_none_or(|location| location_path(file, &location.directory.0).is_none()) {
        return None;
    }
    Some(MediaItem {
        id: format!("{}:generated", message.id.0),
        kind: MediaKind::Image,
        mime: media_mime(file, flavor).unwrap_or("image/png").to_owned(),
        uri: file_url(file),
        name: Some(flavor.basename(file).to_owned()),
        path: None,
        source: None,
        location: location.cloned(),
    })
}

/// The file of `Saved image: <file> (<size>).`, as the greedy `/Saved image: (.+) \(([^()\r\n]+)\)\./` reads it.
fn saved_image(text: &str) -> Option<&str> {
    let start = text.find("Saved image: ")? + "Saved image: ".len();
    let line = text[start..].split(['\r', '\n']).next()?;
    line.rmatch_indices(" (").find_map(|(open, _)| {
        let rest = &line[open + 2..];
        let close = rest.find(['(', ')'])?;
        (open > 0 && close > 0 && rest[close..].starts_with(").")).then(|| &line[..open])
    })
}

/// `deduplicateVisibleImages` over a user message's files, with each file's index among them.
pub fn visible_files(files: &[PromptFileAttachment]) -> impl Iterator<Item = (usize, &PromptFileAttachment)> {
    let mut seen: Vec<(String, &str)> = Vec::new();
    files.iter().enumerate().filter(move |(_, file)| {
        let inline = matches!(file.source, PromptFileSource::Inline(_));
        let Some(mention) = file.mention.as_ref().map(|mention| mention.text.as_str()).filter(|text| !text.is_empty())
        else {
            return true;
        };
        if !file.mime.starts_with("image/") || !inline {
            return true;
        }
        let metadata = serde_json::to_string(&(&file.mime, &file.name, &file.description, mention)).unwrap_or_default();
        let key = (metadata, file.data.0.as_str());
        if seen.contains(&key) {
            return false;
        }
        seen.push(key);
        true
    })
}

fn item(id: String, mime: &str, uri: String, name: Option<String>, source: Option<String>) -> Option<MediaItem> {
    let kind = media_kind(mime, name.as_deref());
    (kind != MediaKind::Other).then(|| MediaItem {
        id,
        kind,
        mime: mime.to_owned(),
        uri,
        name,
        path: None,
        source,
        location: None,
    })
}

/// The blob hash of a `media:<hash>` ref.
pub fn media_hash(uri: &str) -> Option<&str> {
    let hash = uri.strip_prefix("media:")?;
    (hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))).then_some(hash)
}

/// `locationPath`: the `/`-separated path of a server file inside `directory`. On a POSIX server, a backslash is part
/// of a name.
pub fn location_path(file: &str, directory: &str) -> Option<String> {
    let flavor = Flavor::of(directory);
    let relative = flavor.relative(directory, file);
    if relative.is_empty()
        || relative == ".."
        || relative.starts_with(&format!("..{}", flavor.sep()))
        || flavor.is_absolute(&relative)
    {
        return None;
    }
    Some(relative.replace(flavor.sep(), "/"))
}

/// `fileURL`: the `file://` URL of a POSIX or Windows server path. On a POSIX server, a backslash is part of a name.
pub fn file_url(file: &str) -> String {
    let windows = Flavor::of(file) == Flavor::Windows;
    let path = file.replace('%', "%25");
    let path = if windows { path.replace('\\', "/") } else { path.replace('\\', "%5C") };
    let path = if path.starts_with('/') { path } else { format!("/{path}") };
    let mut url = opencode_api::js::parse_url("file:///").expect("a file URL");
    url.set_path(&path);
    url.into()
}

/// `viewerMedia`: each file once, at its first appearance, and where `item`'s file sits, or the last item without one.
pub fn viewer_media(items: &[MediaItem], item: Option<&MediaItem>) -> (Vec<MediaItem>, usize) {
    let mut seen: Vec<String> = Vec::new();
    let unique: Vec<MediaItem> = items
        .iter()
        .filter(|entry| {
            let key = media_source(entry);
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .cloned()
        .collect();
    let index = match item {
        Some(item) => seen.iter().position(|key| *key == media_source(item)).unwrap_or(0),
        None => unique.len().saturating_sub(1),
    };
    (unique, index)
}

/// `mediaName`: the file name without the path a pasted file carries as its name, or the kind. A backslash
/// separates names only in a Windows path.
pub fn media_name(item: &MediaItem) -> String {
    item.name
        .as_deref()
        .map(|name| Flavor::of(name).basename(name))
        .filter(|name| !name.is_empty())
        .map_or_else(|| item.kind.name().to_owned(), str::to_owned)
}

/// `mediaPath`: the item's path on this machine, or a `file:` URL's path on the session's server in that server's
/// flavor: a Windows server's drive or UNC path keeps its backslashes and host.
pub fn media_path(item: &MediaItem) -> Option<String> {
    if let Some(path) = &item.path {
        return Some(path.clone());
    }
    let uri = if has_file_scheme(&item.uri) { Some(item.uri.as_str()) } else { item.source.as_deref() };
    let url = opencode_api::js::parse_url(uri?).ok().filter(|url| url.scheme() == "file")?;
    let raw = url.path();
    let pathname = percent_decode(raw).unwrap_or_else(|| raw.to_owned());
    if let Some(host) = url.host_str().filter(|host| !host.is_empty()) {
        return Some(format!("\\\\{host}{}", pathname.replace('/', "\\")));
    }
    let bytes = pathname.as_bytes();
    if bytes.len() >= 4 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && bytes[3] == b'/' {
        return Some(pathname[1..].replace('/', "\\"));
    }
    Some(pathname)
}

fn has_file_scheme(uri: &str) -> bool {
    uri.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
}

/// `decodeURIComponent`, or `None` for a malformed escape.
pub fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `mediaSource`: a file however its URL is encoded, with a Windows drive in upper case, or the URI itself.
fn media_source(item: &MediaItem) -> String {
    let file = media_path(&MediaItem { path: None, ..item.clone() });
    match file {
        Some(file) => {
            let bytes = file.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_lowercase() && bytes[1] == b':' {
                format!("{}{}", file[..1].to_uppercase(), &file[1..])
            } else {
                file
            }
        }
        None => item.uri.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, kind: MediaKind, mime: &str) -> MediaItem {
        MediaItem {
            id: name.into(),
            kind,
            mime: mime.into(),
            uri: format!("data:{mime};base64,AA"),
            name: Some(name.into()),
            path: None,
            source: None,
            location: None,
        }
    }

    #[test]
    fn kinds_and_playability_follow_the_type_then_the_extension() {
        assert_eq!(media_kind("image/png", None), MediaKind::Image);
        assert_eq!(media_kind("application/octet-stream", Some("clip.MOV")), MediaKind::Video);
        assert_eq!(media_kind("", Some("notes.txt")), MediaKind::Other);
        assert_eq!(media_kind("application/pdf", Some("a.png")), MediaKind::Other);
        assert!(is_playable_video(&named("a.mp4", MediaKind::Video, "video/mp4")));
        assert!(is_playable_video(&named("a.m4v", MediaKind::Video, "video/webm")));
        assert!(!is_playable_video(&named("a.webm", MediaKind::Video, "video/webm")));
    }

    #[test]
    fn names_paths_and_the_viewer_dedupe_files() {
        let mut item = named("C:\\clips\\a.png", MediaKind::Image, "image/png");
        assert_eq!(media_name(&item), "a.png");
        item.name = Some("dir\\a.png".into());
        assert_eq!(media_name(&item), "dir\\a.png");
        item.name = None;
        assert_eq!(media_name(&item), "Image");
        item.uri = "file:///c:/clips/a%20b.png".into();
        assert_eq!(media_path(&item).as_deref(), Some("c:\\clips\\a b.png"));
        item.uri = "file://server/share/a.png".into();
        assert_eq!(media_path(&item).as_deref(), Some("\\\\server\\share\\a.png"));
        assert_eq!(file_url("/tmp/a b%.mp4"), "file:///tmp/a%20b%25.mp4");
        assert_eq!(file_url("C:\\x\\y.mp4"), "file:///C:/x/y.mp4");

        let file = |id: &str, uri: &str| MediaItem {
            id: id.into(),
            uri: uri.into(),
            ..named(id, MediaKind::Video, "video/mp4")
        };
        let items =
            [file("a", "file:///c:/v.mp4"), file("b", "data:video/mp4;base64,AA"), file("c", "file:///C:/v.mp4")];
        let (unique, index) = viewer_media(&items, Some(&items[2]));
        assert_eq!(unique.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(index, 0);
        assert_eq!(viewer_media(&items, None).1, 1);
    }
}
