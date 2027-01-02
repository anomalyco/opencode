//! The media model (`packages/tui/src/component/media/model.ts`): the images and videos a session shows, and how
//! the viewer names them.

use opencode_api::generated::{
    LocationRef, PromptFileAttachment, PromptFileSource, SessionAssetInfo, SessionAssetType, SessionID,
    SessionMessageAssistantContentItem, SessionMessageAssistantTool, SessionMessageInfo, SessionMessageUser,
    ToolContent,
};
use opencode_tui_ui::tool_info::tool_display_content;
use opencode_util::path::Flavor;
use regex::Regex;
use std::sync::LazyLock;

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
    /// A `data:` URI, a `media:<hash>` ref, a [`lazy_uri`], or a `file://` URL of a file on the server's machine.
    /// Shared: a `data:` URI holds the whole file, and the strip, its tiles, the gallery and the viewer all keep the item.
    pub uri: std::sync::Arc<str>,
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
            let uri = crate::routes::session::messages::images::attachment_uri(file);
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

/// The server path of the image that a finished generation's notice says it saved.
pub fn saved_generation(message: &opencode_api::generated::SessionMessageSynthetic) -> Option<&str> {
    let metadata = message.metadata.as_ref()?;
    if !matches!(metadata.get("source")?.as_str()?, "generate_image" | "experimental_image_generate")
        || metadata.get("state")?.as_str()? != "completed"
    {
        return None;
    }
    // The metadata's path lacks the extension; the notice names the saved file, a POSIX or Windows server path.
    saved_image(&message.text)
}

fn generated(
    message: &opencode_api::generated::SessionMessageSynthetic,
    location: Option<&LocationRef>,
    local_server: bool,
) -> Option<MediaItem> {
    let file = saved_generation(message)?;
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
        uri: file_url(file).into(),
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
        uri: uri.into(),
        name,
        path: None,
        source,
        location: None,
    })
}

/// `MentionedFiles`: what checks the videos and images a finished reply names.
pub struct Mentioned<'a> {
    /// This machine's home directory, for `~/` paths, when the server runs here.
    pub home: Option<&'a str>,
    /// Whether a server file exists. Asking may start a check.
    pub exists: &'a dyn Fn(&str, &LocationRef) -> bool,
}

/// The existing videos a finished reply's text parts name and the local images their Markdown shows, each file once at
/// its first mention, with ids `<message>:text:<part>:<mention>` and `<message>:text:<part>:image:<mention>`.
pub fn reply_media(
    message: &opencode_api::generated::SessionMessageAssistant,
    location: &LocationRef,
    mentioned: &Mentioned<'_>,
) -> Vec<MediaItem> {
    if message.time.completed.is_none() {
        return Vec::new();
    }
    let mut named = std::collections::HashSet::new();
    let texts = message.content.iter().filter_map(|part| match part {
        SessionMessageAssistantContentItem::Text(text) => Some(text),
        _ => None,
    });
    texts
        .enumerate()
        .flat_map(|(part, text)| {
            let videos = mentioned_videos(&text.text, &location.directory.0, mentioned.home);
            let images = markdown_images(&text.text, &location.directory.0, mentioned.home);
            let videos =
                videos.into_iter().enumerate().map(|(index, video)| (MediaKind::Video, index.to_string(), video));
            let images = images
                .into_iter()
                .enumerate()
                .map(|(index, image)| (MediaKind::Image, format!("image:{index}"), image));
            let mut items = Vec::new();
            for (kind, index, (file, mime)) in videos.chain(images) {
                if !named.insert(file.clone()) || !(mentioned.exists)(&file, location) {
                    continue;
                }
                items.push(MediaItem {
                    id: format!("{}:text:{part}:{index}", message.id.0),
                    kind,
                    mime: mime.to_owned(),
                    uri: file_url(&file).into(),
                    name: Some(Flavor::of(&file).basename(&file).to_owned()),
                    path: None,
                    source: None,
                    location: Some(location.clone()),
                });
            }
            items
        })
        .collect()
}

/// `mentionedVideos`: the playable videos `text` names, deduplicated with the first mention first, as server paths in
/// the flavor of `directory`: absolute paths, `file://` URLs, `~/` paths given `home`, and paths relative to
/// `directory`. Most replies name no video, and only the lines that do are scanned.
pub fn mentioned_videos(text: &str, directory: &str, home: Option<&str>) -> Vec<(String, &'static str)> {
    let flavor = Flavor::of(directory);
    let mut files: Vec<String> = Vec::new();
    for line in text.split('\n').filter(|line| names_video(line)) {
        for mention in mentions(line) {
            if let Some(file) = mention_path(&mention, flavor, home) {
                let file = flavor.resolve(&[directory, &file]);
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
    }
    // A UNC path, as in a session under `\\\\wsl.localhost`, has no file URL this terminal reads.
    files
        .into_iter()
        .filter_map(|file| {
            let mime = media_mime(&file, flavor).filter(|mime| PLAYABLE.contains(mime))?;
            (!file.starts_with("\\\\")).then_some((file, mime))
        })
        .collect()
}

/// The local images `text` shows in Markdown (`![alt](path)`), deduplicated with the first first, as server paths like
/// [`mentioned_videos`]. Images in fenced or inline code are examples, not pictures.
pub fn markdown_images(text: &str, directory: &str, home: Option<&str>) -> Vec<(String, &'static str)> {
    // A target in angle brackets, or one with parens in it, and a title after either.
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"!\[[^\[\]\r\n]*\]\(\s*(?:<([^<>\r\n]+)>|([^()\r\n]*(?:\([^()\r\n]*\)[^()\r\n]*)*?))(?:\s+(?:"[^"\r\n]*"|'[^'\r\n]*'|\([^()\r\n]*\)))?\s*\)"#,
        )
        .expect("a valid pattern")
    });
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\s+(?:"[^"\r\n]*"|'[^'\r\n]*'|\([^()\r\n]*\))$"#).expect("a valid pattern"));
    if !text.contains("![") {
        return Vec::new();
    }
    let flavor = Flavor::of(directory);
    let mut files: Vec<(String, &'static str)> = Vec::new();
    for line in without_code(text) {
        for image in IMAGE.captures_iter(&line) {
            if image.get(0).is_some_and(|whole| line[..whole.start()].ends_with('\\')) {
                continue;
            }
            let target = match (image.get(1), image.get(2)) {
                (Some(angle), _) => angle.as_str().to_owned(),
                (_, bare) => TITLE.replace(bare.map_or("", |bare| bare.as_str()).trim(), "").trim().to_owned(),
            };
            let target = if has_file_scheme(&target) { target } else { percent_decode(&target).unwrap_or(target) };
            let Some(file) = mention_path(&target, flavor, home) else { continue };
            let file = flavor.resolve(&[directory, &file]);
            let Some(mime) = media_mime(&file, flavor).filter(|mime| mime.starts_with("image/")) else { continue };
            if !file.starts_with("\\\\") && !files.iter().any(|(known, _)| *known == file) {
                files.push((file, mime));
            }
        }
    }
    files
}

/// The lines of `text` outside fenced code, without their code spans.
fn without_code(text: &str) -> Vec<String> {
    let run = |text: &str, c: char| text.len() - text.trim_start_matches(c).len();
    let mut fence: Option<(char, usize)> = None;
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let bare = line.trim_start_matches(' ');
        let marker = ['`', '~'].map(|c| (c, run(bare, c))).into_iter().find(|(_, length)| *length >= 3);
        let marker = marker.filter(|_| line.len() - bare.len() <= 3);
        if let Some((c, length)) = fence {
            if marker.is_some_and(|(close, count)| close == c && count >= length && bare[count..].trim().is_empty()) {
                fence = None;
            }
            continue;
        }
        if marker.is_some() {
            fence = marker;
            continue;
        }
        let (mut prose, mut rest) = (String::new(), line);
        while let Some(open) = rest.find('`') {
            prose.push_str(&rest[..open]);
            let ticks = run(&rest[open..], '`');
            let (span, after) = rest[open..].split_at(ticks);
            // The span ends at the next run of as many backticks; without one they are text.
            let mut close = None;
            let mut at = 0;
            while let Some(next) = after[at..].find('`') {
                let count = run(&after[at + next..], '`');
                if count == ticks {
                    close = Some(at + next + count);
                    break;
                }
                at += next + count;
            }
            prose.push_str(if close.is_some() { " " } else { span });
            rest = &after[close.unwrap_or(0)..];
        }
        prose.push_str(rest);
        lines.push(prose);
    }
    lines
}

/// `PLAYABLE_EXTENSION`: `.mp4`, `.mov` or `.m4v` anywhere in the line, in any case.
fn names_video(line: &str) -> bool {
    line.as_bytes().windows(4).any(|four| {
        four[0] == b'.' && [b"mp4", b"mov", b"m4v"].iter().any(|extension| four[1..].eq_ignore_ascii_case(*extension))
    })
}

/// JavaScript's `\s` under the `u` flag.
fn js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}')
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `[\p{L}\p{N}_]`.
fn word_char(c: char) -> bool {
    static WORD: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}_]$").expect("a valid class"));
    c == '_' || c.is_ascii_alphanumeric() || (!c.is_ascii() && WORD.is_match(c.encode_utf8(&mut [0; 4])))
}

/// A word's delimiters: whitespace, quotes, backticks, parens, brackets and angle brackets.
fn delimiter(c: char) -> bool {
    js_space(c) || matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>')
}

/// `MENTION` at `at`: a backtick span, a quoted span, a link's target, or a word. Returns the match's end and the
/// mention: `Ok` for a span or word, `Err` for a link target, with its title stripped unless in angle brackets.
fn mention_at(chars: &[char], at: usize) -> Option<(usize, Result<String, String>)> {
    let text = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let line_end = |from: usize, stop: &dyn Fn(char) -> bool| {
        chars[from..].iter().position(|c| stop(*c) || *c == '\n').map(|n| from + n)
    };
    let c = chars[at];
    if c == '`'
        && let Some(close) =
            line_end(at + 1, &|c| c == '`').filter(|close| chars.get(*close) == Some(&'`') && *close > at + 1)
    {
        return Some((close + 1, Ok(text(at + 1, close))));
    }
    for quote in ['"', '\''] {
        if c == quote && (at == 0 || !word_char(chars[at - 1])) {
            let close =
                line_end(at + 1, &|c| c == quote).filter(|close| chars.get(*close) == Some(&quote) && *close > at + 1);
            if let Some(close) = close.filter(|close| chars.get(close + 1).is_none_or(|next| !word_char(*next))) {
                return Some((close + 1, Ok(text(at + 1, close))));
            }
        }
    }
    if c == '['
        && let Some(close) = line_end(at + 1, &|c| c == '[' || c == ']').filter(|close| chars.get(*close) == Some(&']'))
        && chars.get(close + 1) == Some(&'(')
        && let Some((end, target, angle)) = link_target(chars, close + 2)
    {
        let target = if angle { target } else { strip_title(&target).to_owned() };
        return Some((end, Err(target)));
    }
    word_at(chars, at).map(|(end, word)| (end, Ok(word)))
}

/// A link's target after its `(`: `<target>)`, else a target with single-level parens, then `)`; whether it was in angle
/// brackets.
fn link_target(chars: &[char], from: usize) -> Option<(usize, String, bool)> {
    if chars.get(from) == Some(&'<') {
        let close = chars[from + 1..].iter().position(|c| matches!(c, '<' | '>' | '\n')).map(|n| from + 1 + n);
        if let Some(close) = close.filter(|close| chars.get(*close) == Some(&'>') && *close > from + 1)
            && chars.get(close + 1) == Some(&')')
        {
            return Some((close + 2, chars[from + 1..close].iter().collect(), true));
        }
    }
    let mut index = from;
    loop {
        match chars.get(index)? {
            ')' => return Some((index + 1, chars[from..index].iter().collect(), false)),
            '\n' => return None,
            '(' => {
                let close =
                    chars[index + 1..].iter().position(|c| matches!(c, '(' | ')' | '\n')).map(|n| index + 1 + n)?;
                if chars[close] != ')' {
                    return None;
                }
                index = close + 1;
            }
            _ => index += 1,
        }
    }
}

/// `WORD` at `at`: an optional `(`, then non-delimiters and paren groups such as `(1)`, then an optional `)`;
/// the word leaves out the outer parens.
fn word_at(chars: &[char], at: usize) -> Option<(usize, String)> {
    let body = |start: usize| -> Option<usize> {
        let mut index = start;
        loop {
            match chars.get(index) {
                Some(c) if !delimiter(*c) => index += 1,
                Some('(') => {
                    let close = chars[index + 1..].iter().position(|c| delimiter(*c)).map(|n| index + 1 + n);
                    match close {
                        Some(close) if chars[close] == ')' => index = close + 1,
                        _ => break,
                    }
                }
                _ => break,
            }
        }
        (index > start).then_some(index)
    };
    let (start, end) = match (chars[at] == '(').then(|| body(at + 1)).flatten() {
        Some(end) => (at + 1, end),
        None => (at, body(at)?),
    };
    let word = chars[start..end].iter().collect();
    let end = if chars.get(end) == Some(&')') { end + 1 } else { end };
    Some((end, word))
}

/// The paths a line's link targets, words and spans may be. A span with spaces may hold several, as in `ffmpeg -i
/// in.mov out.mp4`, so its words count too, and only as words: nothing in a span is decoded or read as a link.
fn mentions(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let Some((end, mention)) = mention_at(&chars, at) else {
            at += 1;
            continue;
        };
        at = end.max(at + 1);
        match mention {
            Err(target) => {
                // A link target is one URL: a title may follow it, and a path in it may be %-escaped.
                let target = target.trim_matches(js_space).to_owned();
                let file = target.get(..5).is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
                found.push(if file { target } else { percent_decode(&target).unwrap_or(target) });
            }
            Ok(span) => {
                let span = span.trim_matches(js_space).to_owned();
                if !span.chars().any(js_space) {
                    found.push(word(&span));
                    continue;
                }
                let words: Vec<char> = span.chars().collect();
                let mut index = 0;
                let mut parts = vec![span.clone()];
                while index < words.len() {
                    match word_at(&words, index) {
                        Some((end, part)) => {
                            parts.push(word(&part));
                            index = end.max(index + 1);
                        }
                        None => index += 1,
                    }
                }
                found.extend(parts);
            }
        }
    }
    found
}

/// A target's title: `path "title"` at its end.
fn strip_title(target: &str) -> &str {
    let Some(rest) = target.strip_suffix('"') else { return target };
    let Some(open) = rest.rfind('"') else { return target };
    let before = &rest[..open];
    match before.chars().last() {
        Some(c) if js_space(c) && !rest[open + 1..].contains('\n') => &before[..before.len() - c.len_utf8()],
        _ => target,
    }
}

/// `word`: a word ends before a sentence's punctuation, may be wrapped in `*` emphasis, and names the value of a
/// `key=value` flag such as `--output=out.mp4`. A lone `*` stays, so a glob is still one.
fn word(text: &str) -> String {
    const PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?', '。', '、', '，', '．', '；', '：', '！', '？', '…'];
    let bare = text.trim_end_matches(PUNCTUATION);
    let bare = bare.trim_end_matches('*');
    let stars = bare.len() - bare.trim_start_matches('*').len();
    let bare = match bare[stars..].chars().next() {
        Some(next) if stars > 0 && !matches!(next, '*' | '/' | '.' | '\\') => &bare[stars..],
        _ => bare,
    };
    let key = bare.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').count();
    if key > 0 && bare[key..].starts_with('=') { bare[key + 1..].to_owned() } else { bare.to_owned() }
}

/// `mentionPath`: the server path a mention names, if any.
fn mention_path(mention: &str, flavor: Flavor, home: Option<&str>) -> Option<String> {
    // A glob, or a URL's query, names no one file.
    if mention.contains(['*', '?']) {
        return None;
    }
    let file = if has_file_scheme(mention) { file_url_path(mention)? } else { mention.to_owned() };
    let bytes = file.as_bytes();
    // A UNC path or a protocol-relative URL names another host, which a check would contact.
    if file.is_empty() || (bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/')) {
        return None;
    }
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/') {
        return (flavor == Flavor::Windows).then_some(file);
    }
    // Other schemes, such as http:, data:, and media:, name no server file.
    let scheme = bytes.iter().position(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')));
    if bytes[0].is_ascii_alphabetic() && scheme.is_some_and(|end| end > 0 && bytes[end] == b':') {
        return None;
    }
    if bytes.len() >= 2 && bytes[0] == b'~' && matches!(bytes[1], b'\\' | b'/') {
        return home.map(|home| flavor.join(&[home, &file[2..]]));
    }
    Some(file)
}

/// `fileURLPath`: a local `file:` URL's path, without a fragment or another host.
fn file_url_path(mention: &str) -> Option<String> {
    let url = opencode_api::js::parse_url(mention).ok()?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "file" || url.fragment().is_some_and(|fragment| !fragment.is_empty()) || !host.is_empty() {
        return None;
    }
    let path = percent_decode(url.path())?;
    let bytes = path.as_bytes();
    let drive =
        bytes.len() >= 4 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && bytes[3] == b'/';
    Some(if drive { path[1..].to_owned() } else { path })
}

/// `lazy:<session>:<sha256>`: an inline file of an unloaded message, kept by the hash of its bytes rather than the
/// bytes. The message is the first part of the item's id.
pub fn lazy_uri(session: &str, bytes: &[u8]) -> String {
    format!("lazy:{session}:{}", opencode_util::hash::sha256_hex(bytes))
}

/// The session and hash of a [`lazy_uri`].
pub fn lazy(uri: &str) -> Option<(&str, &str)> {
    uri.strip_prefix("lazy:")?.rsplit_once(':')
}

/// `blob:<blobID>` or `blob:<blobID>:<sha256>`: an indexed asset backed by `BlobV2`.
pub fn blob_uri(blob_id: &str, hash: Option<&str>) -> String {
    match hash {
        Some(hash) => format!("blob:{blob_id}:{hash}"),
        None => format!("blob:{blob_id}"),
    }
}

/// The blob ID and optional `sha256` hash of a [`blob_uri`].
pub fn blob(uri: &str) -> Option<(&str, Option<&str>)> {
    let rest = uri.strip_prefix("blob:")?;
    let (id, hash) = match rest.split_once(':') {
        Some((id, hash)) if is_sha256(hash) => (id, Some(hash)),
        Some(_) => return None,
        None => (rest, None),
    };
    let valid = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    valid.then_some((id, hash))
}

/// Converts an indexed session asset into a [`MediaItem`], skipping non-visual assets and files the viewer cannot read
/// (non-`"local"` environments without a blob, or remote files outside `location`).
pub fn from_asset(
    session: &SessionID,
    asset: &SessionAssetInfo,
    location: Option<&LocationRef>,
    local_server: bool,
) -> Option<MediaItem> {
    let kind = match asset.r#type {
        SessionAssetType::Image => MediaKind::Image,
        SessionAssetType::Video => MediaKind::Video,
        SessionAssetType::Audio | SessionAssetType::Document | SessionAssetType::Unknown(_) => return None,
    };
    let hash = asset.key.strip_prefix("sha256:").filter(|hash| is_sha256(hash));
    // Never turn a sandbox/non-local path into a `file://` URL that `local_file` or "Reveal folder" could use.
    let local_path = asset.path.as_deref().filter(|_| asset.environment_id.as_deref() == Some("local"));
    let (uri, source) = match (&asset.blob_id, local_path, hash) {
        (Some(blob_id), local_path, hash) => (blob_uri(&blob_id.0, hash), local_path.map(file_url)),
        (None, Some(path), _) => {
            let flavor = Flavor::of(path);
            let absolute = (path.starts_with('/') && !path.starts_with("//"))
                || (flavor == Flavor::Windows && !path.starts_with("\\\\"));
            if !absolute || (!local_server && location.is_none_or(|at| location_path(path, &at.directory.0).is_none()))
            {
                return None;
            }
            (file_url(path), None)
        }
        (None, None, Some(hash)) => (format!("lazy:{}:{hash}", session.0), None),
        (None, None, None) => return None,
    };
    Some(MediaItem {
        id: asset.id.clone(),
        kind,
        mime: asset.mime.clone(),
        uri: uri.into(),
        name: asset.name.clone(),
        path: None,
        source,
        location: location.cloned(),
    })
}

/// The hash of an inline file's bytes, which a data URI, a [`lazy_uri`], a hashed [`blob_uri`] and a media ref of the
/// same bytes share. A data URI hashes once: its hash is kept by its item and the end of its bytes, which a draft's
/// next file changes.
pub fn content_key(item: &MediaItem) -> Option<std::sync::Arc<str>> {
    type Keys = std::collections::HashMap<(String, usize, String), std::sync::Arc<str>>;
    thread_local!(static KEYS: std::cell::RefCell<Keys> = std::cell::RefCell::default());
    if let Some(hash) = media_hash(&item.uri)
        .or_else(|| lazy(&item.uri).map(|(_, hash)| hash))
        .or_else(|| blob(&item.uri).and_then(|(_, hash)| hash))
    {
        return Some(format!("sha256:{hash}").into());
    }
    if !item.uri.starts_with("data:") {
        return None;
    }
    let tail = item.uri.get(item.uri.len().saturating_sub(64)..).unwrap_or_default();
    let memo = (item.id.clone(), item.uri.len(), tail.to_owned());
    if let Some(key) = KEYS.with_borrow(|keys| keys.get(&memo).cloned()) {
        return Some(key);
    }
    let bytes = opencode_tui_ui::prompt_input::attach::data_uri(&item.uri)?;
    let key: std::sync::Arc<str> = format!("sha256:{}", opencode_util::hash::sha256_hex(&bytes)).into();
    KEYS.with_borrow_mut(|keys| {
        if keys.len() >= 1024 {
            keys.clear();
        }
        keys.insert(memo, key.clone());
    });
    Some(key)
}

/// The blob hash of a `media:<hash>` ref.
pub fn media_hash(uri: &str) -> Option<&str> {
    uri.strip_prefix("media:").filter(|hash| is_sha256(hash))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `locationPath`: the `/`-separated path of a server file inside `directory`. On a POSIX server, a backslash is part
/// of a name.
pub fn location_path(file: &str, directory: &str) -> Option<String> {
    let flavor = Flavor::of(directory);
    // A path of the other flavor, such as a drive path on a POSIX server, is not inside the directory.
    if !flavor.is_absolute(file) {
        return None;
    }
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
    let mut seen: Vec<std::sync::Arc<str>> = Vec::new();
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
    let uri = if has_file_scheme(&item.uri) { Some(&*item.uri) } else { item.source.as_deref() };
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

/// `mediaFileKey`: [`media_path`] spelled one way for every spelling of the file: a Windows drive whatever its
/// letter's case.
pub fn media_file_key(item: &MediaItem) -> Option<String> {
    let file = media_path(item)?;
    let bytes = file.as_bytes();
    Some(if bytes.len() >= 2 && bytes[0].is_ascii_lowercase() && bytes[1] == b':' {
        format!("{}{}", file[..1].to_uppercase(), &file[1..])
    } else {
        file
    })
}

/// `mediaSource`: a file however its URL is encoded, the [`content_key`] of an inline file, or the URI itself, shared.
pub fn media_source(item: &MediaItem) -> std::sync::Arc<str> {
    let file = media_file_key(&MediaItem { path: None, ..item.clone() }).map(Into::into);
    file.or_else(|| content_key(item)).unwrap_or_else(|| item.uri.clone())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn info(value: serde_json::Value) -> SessionAssetInfo {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn from_asset_handles_blobs_local_guard_and_legacy_keys() {
        let session = SessionID("ses_1".into());
        let loc = LocationRef { directory: "/work".into(), workspace_id: None };
        let hash = opencode_util::hash::sha256_hex(b"img");
        let base = |extra: serde_json::Value| {
            let mut obj = serde_json::json!({
                "id": "m1:0", "sessionID": "ses_1", "messageID": "m1", "source": "user",
                "type": "image", "mime": "image/png", "key": format!("sha256:{hash}"),
                "time": { "created": 1, "updated": 1 },
            });
            for (k, v) in extra.as_object().unwrap() {
                obj[k] = v.clone();
            }
            info(obj)
        };

        // Blob with hash matches inline data URI via content_key / media_source.
        let blob_item = from_asset(&session, &base(serde_json::json!({ "blobID": "blob_abc" })), None, false).unwrap();
        assert_eq!(&*blob_item.uri, format!("blob:blob_abc:{hash}"));
        let inline = MediaItem { uri: "data:image/png;base64,aW1n".into(), ..blob_item.clone() };
        assert_eq!(media_source(&blob_item), media_source(&inline));

        // Dual-field local keeps file:// source; non-local strips path so no file:// is emitted.
        let dual_local = from_asset(
            &session,
            &base(serde_json::json!({ "blobID": "blob_abc", "key": "file:local:/work/a.png", "path": "/work/a.png", "environmentID": "local" })),
            Some(&loc),
            false,
        )
        .unwrap();
        assert_eq!(&*dual_local.uri, "blob:blob_abc");
        assert_eq!(dual_local.source.as_deref(), Some("file:///work/a.png"));
        let dual_sandbox = from_asset(
            &session,
            &base(serde_json::json!({ "blobID": "blob_abc", "key": "file:wrk_1:/etc/a.png", "path": "/etc/a.png", "environmentID": "wrk_1" })),
            Some(&loc),
            true,
        )
        .unwrap();
        assert_eq!(dual_sandbox.source, None);
        assert_eq!(media_path(&dual_sandbox), None);

        // Path-only: non-local rejected; remote outside location rejected; inside/local accepted.
        let path_only = |env: &str, path: &str| {
            base(serde_json::json!({ "key": format!("file:{env}:{path}"), "path": path, "environmentID": env }))
        };
        assert!(from_asset(&session, &path_only("wrk_1", "/work/a.png"), Some(&loc), true).is_none());
        assert!(from_asset(&session, &path_only("local", "/out/a.png"), Some(&loc), false).is_none());
        assert!(from_asset(&session, &path_only("local", "/out/a.png"), Some(&loc), true).is_some());
        assert_eq!(
            &*from_asset(&session, &path_only("local", "/work/a.png"), Some(&loc), false).unwrap().uri,
            "file:///work/a.png"
        );

        // Legacy hash without blobID -> lazy URI; audio/document skipped; invalid blob URIs rejected.
        let legacy = from_asset(&session, &base(serde_json::json!({})), None, false).unwrap();
        assert_eq!(&*legacy.uri, format!("lazy:ses_1:{hash}"));
        assert!(
            from_asset(&session, &base(serde_json::json!({ "type": "audio", "mime": "audio/mpeg" })), None, true)
                .is_none()
        );
        assert!(
            from_asset(
                &session,
                &base(serde_json::json!({ "type": "document", "mime": "application/pdf" })),
                None,
                true
            )
            .is_none()
        );
        assert_eq!(blob("blob:../escape"), None);
        assert_eq!(blob("blob:blob_abc:short"), None);
    }
}
