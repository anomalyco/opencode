//! Inline-code media mention scanning, folder inheritance, path deduplication, and fallback
//! lookup targets (`markdown-image.ts`, `runtime/server/image.ts`, `opencode#68464`).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use opencode_kit::machine_path::is_machine_path;
use opencode_kit::path::{
    INLINE_AUDIO_EXTENSIONS, INLINE_IMAGE_EXTENSIONS, INLINE_VIDEO_EXTENSIONS, basename,
    infer_home, mentions_inline_media,
};
use rune_markdown::{Event, Options, Parser, ReferenceDefinitions, Tag, TagEnd};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaTag {
    Image,
    Video,
    Audio,
}

/// True when `path` ends with a supported raster/SVG image extension (including bare suffixes).
pub(crate) fn has_image_suffix(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, e)| INLINE_IMAGE_EXTENSIONS.iter().any(|&x| x.eq_ignore_ascii_case(e)))
}

fn file_extension_str(path: &str) -> Option<&str> {
    let name = basename(path);
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext)
}

/// Extension of `path` after its final `.` in the filename, lowercased.
pub fn file_extension(path: &str) -> Option<String> {
    file_extension_str(path).map(str::to_ascii_lowercase)
}

/// The media kind a file named in inline code represents, chosen by its extension.
pub fn inline_media_tag(path: &str) -> Option<MediaTag> {
    let ext = file_extension_str(path)?;
    if INLINE_IMAGE_EXTENSIONS.iter().any(|&x| x.eq_ignore_ascii_case(ext)) {
        Some(MediaTag::Image)
    } else if INLINE_VIDEO_EXTENSIONS.iter().any(|&x| x.eq_ignore_ascii_case(ext)) {
        Some(MediaTag::Video)
    } else if INLINE_AUDIO_EXTENSIONS.iter().any(|&x| x.eq_ignore_ascii_case(ext)) {
        Some(MediaTag::Audio)
    } else {
        None
    }
}

/// `scheme://` at the start (`/^[a-z][a-z0-9+.-]*:\/\//i`).
fn has_scheme(text: &str) -> bool {
    let Some((head, _)) = text.split_once("://") else { return false };
    let mut chars = head.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

/// Whether inline code reads as a path (`inlineCodeKind(text) === "path"`).
pub fn inline_code_reads_as_path(text: &str) -> bool {
    if text.is_empty() || text.contains(char::is_whitespace) || has_scheme(text) {
        return false;
    }
    if text.contains(['{', '}', '<', '>', '"', '\'', '`', ';', '=', '|', '&', '*', ',']) {
        return false;
    }
    if browser_policy::is_raw_unc_href(text) || text.starts_with("//") || text.starts_with("\\\\") {
        return false;
    }
    text.contains(['.', '/', '\\']) && text.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_media_mention(code: &str) -> bool {
    let text = code.trim();
    !text.starts_with('@')
        && !text.starts_with('-')
        && inline_code_reads_as_path(text)
        && inline_media_tag(text).is_some()
}

/// The path a piece of inline code names when it reads as a media file, with forward slashes.
/// `@shot.png` is a mention and `-o.mp4` is a flag, not paths.
pub fn media_mention_path(code: &str) -> Option<String> {
    is_media_mention(code).then(|| code.trim().replace('\\', "/"))
}

fn is_rooted_or_home(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("~/")
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && path.as_bytes()[2] == b'/')
}

/// The folder a piece of inline code names: an absolute or home path ending in a slash.
pub fn media_folder_path(code: &str) -> Option<String> {
    let text = code.trim().replace('\\', "/");
    if text.contains(char::is_whitespace)
        || text.starts_with("//")
        || !is_rooted_or_home(&text)
        || !text.ends_with('/')
    {
        return None;
    }
    Some(text)
}

/// Whether two paths name the same file across absolute, relative, and bare-name forms.
pub fn same_media_file(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let replaced = s.replace('\\', "/");
        replaced.strip_prefix("./").unwrap_or(&replaced).to_owned()
    };
    let left = norm(a);
    let right = norm(b);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    left == right
        || (left.len() > right.len()
            && left.ends_with(&right)
            && left.as_bytes()[left.len() - right.len() - 1] == b'/')
        || (right.len() > left.len()
            && right.ends_with(&left)
            && right.as_bytes()[right.len() - left.len() - 1] == b'/')
}

/// Where each relative media file is looked for first: in the folder named last before it.
pub fn media_folders(codes: &[(&str, Option<&str>)]) -> HashMap<String, String> {
    let mut folders = HashMap::new();
    let mut current: Option<String> = None;
    for &(text, media) in codes {
        match media {
            None => {
                if let Some(folder) = media_folder_path(text) {
                    current = Some(folder);
                }
            }
            Some(path) => {
                if let Some(folder) = &current
                    && !is_rooted_or_home(path)
                {
                    folders.entry(path.to_owned()).or_insert_with(|| format!("{folder}{path}"));
                }
            }
        }
    }
    folders
}

/// Matches `rune-kit-core`'s `markdown::parser::PARSER_MAX_BLOCK_DEPTH` so media discovery agrees
/// with the renderer on deeply nested lists and blockquotes.
const PARSER_MAX_BLOCK_DEPTH: usize = 1024;

fn md_options() -> Options {
    Options::ENABLE_TABLES
        | Options::TABLES_INTERRUPT_PARAGRAPH
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
}

#[inline]
pub(crate) fn markdown_parser(src: &str) -> Parser<'_> {
    markdown_parser_with(src, Options::empty())
}

pub(crate) fn markdown_parser_with(src: &str, extra: Options) -> Parser<'_> {
    Parser::new_ext_with_max_block_depth(src, md_options() | extra, PARSER_MAX_BLOCK_DEPTH)
}

/// Visits non-fenced, non-link inline code spans from Markdown in document order, stopping early
/// when `visit` returns `true`, and returns whether any call returned `true`.
fn any_inline_code_span(markdown: &str, mut visit: impl FnMut(&str) -> bool) -> bool {
    let (mut link_depth, mut code_block_depth) = (0usize, 0usize);
    for event in markdown_parser(markdown) {
        match event {
            Event::Start(Tag::Link { .. }) => link_depth += 1,
            Event::Start(Tag::CodeBlock(_)) => code_block_depth += 1,
            Event::End(TagEnd::Link) => link_depth = link_depth.saturating_sub(1),
            Event::End(TagEnd::CodeBlock) => code_block_depth = code_block_depth.saturating_sub(1),
            Event::Code(text) if link_depth == 0 && code_block_depth == 0 => {
                if visit(&text) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether `markdown` names at least one supported media file in a non-fenced, non-link inline
/// code span, matching `!media_mentions(markdown).is_empty()` without collecting paths.
pub fn has_media_mentions(markdown: &str) -> bool {
    mentions_inline_media(markdown) && any_inline_code_span(markdown, is_media_mention)
}

/// All media files a Markdown source names in inline code, each once, in order.
pub fn media_mentions(markdown: &str) -> Vec<String> {
    if !mentions_inline_media(markdown) {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    any_inline_code_span(markdown, |code| {
        if let Some(path) = media_mention_path(code)
            && seen.insert(path.clone())
        {
            out.push(path);
        }
        false
    });
    out
}

/// Folder hints for each relative media mention in `markdown`.
pub fn media_mention_folders(markdown: &str) -> HashMap<String, String> {
    if !mentions_inline_media(markdown) {
        return HashMap::new();
    }
    let mut spans = Vec::new();
    any_inline_code_span(markdown, |code| {
        spans.push(code.to_owned());
        false
    });
    let pairs: Vec<(&str, Option<String>)> =
        spans.iter().map(|text| (text.as_str(), media_mention_path(text))).collect();
    let refs: Vec<(&str, Option<&str>)> = pairs.iter().map(|(t, m)| (*t, m.as_deref())).collect();
    media_folders(&refs)
}

/// Candidate paths to try for `path` given session `directory`, optional `folder_hint`, and
/// `lookup` (`readLocalImage` + `readTargets` in `packages/app/src/runtime/server/image.ts`).
pub fn candidate_paths(
    directory: Option<&str>,
    path: &str,
    folder_hint: Option<&str>,
    lookup: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |cand: String| {
        if !cand.is_empty() && !out.iter().any(|existing: &String| existing == &cand) {
            out.push(cand);
        }
    };
    if let Some(hint) = folder_hint {
        push_unique(hint.to_owned());
    }
    if is_machine_path(path) {
        push_unique(path.to_owned());
        return out;
    }
    if !lookup {
        push_unique(path.to_owned());
        return out;
    }
    let dir = directory.unwrap_or("");
    let home = if dir.is_empty() { String::new() } else { infer_home(dir).replace('\\', "/") };
    let written = if !home.is_empty() && (path.starts_with("~/") || path.starts_with("~\\")) {
        format!("{home}{}", &path[1..])
    } else {
        path.to_owned()
    };
    let normalized = written.replace('\\', "/");
    let rooted = normalized.starts_with('/')
        || (normalized.len() >= 3
            && normalized.as_bytes()[0].is_ascii_alphabetic()
            && normalized.as_bytes()[1] == b':'
            && normalized.as_bytes()[2] == b'/');
    push_unique(written.clone());
    let without_drive = if normalized.len() >= 2
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
    {
        &normalized[2..]
    } else {
        normalized.as_str()
    };
    let parts: Vec<&str> = without_drive
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if rooted && !parts.is_empty() {
        push_unique(parts.join("/"));
    }
    let project_name = basename(dir);
    if !project_name.is_empty()
        && parts.len() > 1
        && let Some(pos) = parts[..parts.len() - 1].iter().rposition(|&p| p == project_name)
    {
        let tail = parts[pos + 1..].join("/");
        if !tail.is_empty() {
            push_unique(tail);
        }
    }
    out
}

/// One Markdown block (paragraph, list item, heading, or table) and the inline-code media files
/// it names in order, along with the byte offset where the gallery should be inserted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineGroup {
    /// Byte offset in `src` immediately after the block (or before a nested list inside `li`).
    pub insert_at: usize,
    /// All media files this line names (including any skipped ones, for fold-key stability).
    pub mentioned: Vec<String>,
    /// Media files this line actually displays (excluding already-seen and skipped files).
    pub paths: Vec<String>,
}

/// Extracts per-line media galleries from `markdown` in document order, deduplicating against
/// explicit `![...](path)` Markdown images, earlier lines in the same reply, and `skip`.
pub fn extract_line_groups(markdown: &str, skip: &[String]) -> (Vec<LineGroup>, HashMap<String, String>) {
    reply_groups(markdown, skip, None)
}

pub(crate) fn reply_groups(
    markdown: &str,
    skip: &[String],
    indexed: Option<&[super::index::ReplyAsset]>,
) -> (Vec<LineGroup>, HashMap<String, String>) {
    if indexed.map_or_else(|| !mentions_inline_media(markdown), |rows| rows.is_empty()) {
        return (Vec::new(), HashMap::new());
    }
    // Collect explicit Markdown image sources first so mentions never duplicate them.
    let mut seen: Vec<String> = Vec::new();
    let mut spans: Vec<(&str, Option<String>)> = Vec::new();
    let mut link_depth = 0usize;
    let mut code_block_depth = 0usize;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TagKind {
        Other,
        Link,
        CodeBlock,
        Block,
        Item,
        List,
    }

    struct ActiveBlock {
        insert_at: usize,
        has_nested_list: bool,
        is_item: bool,
        mentions: Vec<String>,
    }

    let mut tag_stack: Vec<TagKind> = Vec::new();
    let mut block_stack: Vec<ActiveBlock> = Vec::new();
    let mut raw_blocks: Vec<(usize, Vec<String>)> = Vec::new();

    for (event, range) in markdown_parser(markdown).into_offset_iter() {
        match event {
            Event::Start(tag) => match tag {
                Tag::Image { dest_url, .. } => {
                    seen.push(dest_url.replace('\\', "/"));
                    // Alt text belongs to the explicit image, not to an independent gallery.
                    link_depth += 1;
                    tag_stack.push(TagKind::Link);
                }
                Tag::Link { dest_url, .. } => {
                    if let (Some(block), Some(rows)) = (block_stack.last_mut(), indexed)
                        && let Some(row) = rows.iter().find(|row| row.text.as_ref() == dest_url.as_ref())
                    {
                        block.mentions.push(row.path.to_string());
                    }
                    link_depth += 1;
                    tag_stack.push(TagKind::Link);
                }
                Tag::CodeBlock(_) => {
                    code_block_depth += 1;
                    tag_stack.push(TagKind::CodeBlock);
                }
                Tag::Item => {
                    block_stack.push(ActiveBlock {
                        insert_at: range.end,
                        has_nested_list: false,
                        is_item: true,
                        mentions: Vec::new(),
                    });
                    tag_stack.push(TagKind::Item);
                }
                Tag::List(_) => {
                    // Place an item's gallery before its first nested list.
                    if let Some(top) = block_stack.last_mut()
                        && top.is_item
                        && !top.has_nested_list
                    {
                        top.has_nested_list = true;
                        top.insert_at = range.start;
                    }
                    tag_stack.push(TagKind::List);
                }
                Tag::Paragraph | Tag::Heading { .. } | Tag::Table(_) => {
                    // Inside a list item, attach mentions to the list item so nested lists stay under.
                    if block_stack.last().is_some_and(|b| b.is_item) {
                        tag_stack.push(TagKind::Other);
                    } else {
                        block_stack.push(ActiveBlock {
                            insert_at: range.end,
                            has_nested_list: false,
                            is_item: false,
                            mentions: Vec::new(),
                        });
                        tag_stack.push(TagKind::Block);
                    }
                }
                _ => tag_stack.push(TagKind::Other),
            },
            Event::End(_) => match tag_stack.pop() {
                Some(TagKind::Link) => link_depth = link_depth.saturating_sub(1),
                Some(TagKind::CodeBlock) => code_block_depth = code_block_depth.saturating_sub(1),
                Some(TagKind::Block | TagKind::Item) => {
                    if let Some(done) = block_stack.pop()
                        && !done.mentions.is_empty()
                    {
                        raw_blocks.push((done.insert_at, done.mentions));
                    }
                }
                _ => {}
            },
            Event::Text(text) if link_depth == 0 && code_block_depth == 0 && indexed.is_some() => {
                if let (Some(block), Some(rows)) = (block_stack.last_mut(), indexed) {
                    for row in rows {
                        if row.occurs_in(&text) {
                            block.mentions.push(row.path.to_string());
                        }
                    }
                }
            }
            Event::Code(text) if link_depth == 0 && code_block_depth == 0 => {
                if let Some(rows) = indexed {
                    if let Some(block) = block_stack.last_mut()
                        && let Some(row) = rows.iter().find(|row| row.text.as_ref() == text.trim())
                    {
                        block.mentions.push(row.path.to_string());
                    }
                    continue;
                }
                let raw = &markdown[range.clone()];
                let trimmed = raw.trim_matches('`');
                let media = media_mention_path(&text);
                if let Some(ref m) = media
                    && let Some(block) = block_stack.last_mut()
                {
                    block.mentions.push(m.clone());
                }
                spans.push((trimmed, media));
            }
            _ => {}
        }
    }

    let span_refs: Vec<(&str, Option<&str>)> = spans.iter().map(|(t, m)| (*t, m.as_deref())).collect();
    let folders = media_folders(&span_refs);

    raw_blocks.sort_by_key(|(at, _)| *at);
    let mut groups = Vec::new();
    for (insert_at, block_mentions) in raw_blocks {
        let mut mentioned = Vec::new();
        let mut paths = Vec::new();
        for path in block_mentions {
            if seen.iter().any(|other| same_media_file(other, &path)) {
                continue;
            }
            seen.push(path.clone());
            mentioned.push(path.clone());
            if !skip.iter().any(|other| same_media_file(other, &path)) {
                paths.push(path);
            }
        }
        if !paths.is_empty() {
            groups.push(LineGroup { insert_at, mentioned, paths });
        }
    }
    (groups, folders)
}

pub(crate) fn middle_truncate(path: &str, max_chars: usize) -> String {
    if max_chars < 8 || path.len() <= max_chars || path.chars().count() <= max_chars {
        return path.to_owned();
    }
    let budget = max_chars - 1;
    let file_tail = path.rfind(['/', '\\']).map_or(0, |i| path[i..].chars().count());
    let tail_len = if file_tail > 0 && file_tail + 12 <= budget {
        file_tail.max((budget * 3) / 5)
    } else {
        (budget * 3) / 5
    };
    let head_len = budget.saturating_sub(tail_len).max(6);
    let tail_len = budget.saturating_sub(head_len);
    let head_end = path.char_indices().nth(head_len).map_or(path.len(), |(i, _)| i);
    let tail_start = if tail_len == 0 {
        path.len()
    } else {
        path.char_indices().rev().nth(tail_len - 1).map_or(0, |(i, _)| i)
    };
    let head = &path[..head_end];
    let tail = &path[tail_start..];
    let mut out = String::with_capacity(head.len() + '\u{2026}'.len_utf8() + tail.len());
    out.push_str(head);
    out.push('\u{2026}');
    out.push_str(tail);
    out
}

pub(crate) fn format_reference_defs(defs: &ReferenceDefinitions<'_>) -> String {
    let mut out = String::new();
    for (label, def) in defs.iter() {
        if def.dest.contains(['<', '>']) {
            continue;
        }
        out.push_str("\n\n[");
        out.push_str(label.as_str());
        out.push_str("]: <");
        for piece in def.dest.split(['\r', '\n']) {
            out.push_str(piece);
        }
        out.push('>');
        if let Some(title) = &def.title {
            let title: &str = title;
            out.push_str(" \"");
            let mut last = 0;
            for (i, b) in title.bytes().enumerate() {
                let repl = match b {
                    b'\r' | b'\n' => " ",
                    b'"' => "\\\"",
                    _ => continue,
                };
                out.push_str(&title[last..i]);
                out.push_str(repl);
                last = i + 1;
            }
            out.push_str(&title[last..]);
            out.push('"');
        }
    }
    out
}

/// Formats Markdown reference definitions so split slices keep link targets intact.
pub fn reference_definitions(src: &str) -> String {
    format_reference_defs(markdown_parser(src).reference_definitions())
}

/// Whether `slice` produces visible Markdown when rendered with `ref_defs`.
pub fn has_visible_markdown(slice: &str, ref_defs: &str) -> bool {
    if slice.trim().is_empty() {
        return false;
    }
    if ref_defs.is_empty() {
        return true;
    }
    let full = format!("{slice}{ref_defs}");
    markdown_parser(&full).next().is_some()
}

/// The host to ask a favicon for: a public name, not GitHub's (it keeps its mark), nor a
/// reserved, local, credentialed, or private one (`publicFaviconHost`, `privateFaviconSuffix`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn favicon_host(url: &str) -> Option<String> {
    if !browser_policy::is_public_http_url(url) {
        return None;
    }
    let rest = url.split_once("://").filter(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.split(':').next()?.to_ascii_lowercase();
    if host == "github.com" || host == "home.arpa" || host.ends_with(".home.arpa") {
        return None;
    }
    const PRIVATE: [&str; 9] = [".alt", ".example", ".internal", ".invalid", ".local", ".localhost", ".onion", ".test", ".ts.net"];
    if PRIVATE.iter().any(|s| host.ends_with(s)) {
        return None;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels.last()?;
    let public = labels.len() >= 2
        && (2..=63).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_lowercase())
        && labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    // Desktop asks with the URL's host, port included.
    public.then(|| authority.to_ascii_lowercase())
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn percent_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub(crate) fn percent_decode_path(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().filter(|p| !p.chars().any(char::is_control) && !p.starts_with("//"))
}

/// Range helper for splitting a document at `LineGroup::insert_at` offsets.
pub fn split_ranges(len: usize, groups: &[LineGroup]) -> Vec<(Range<usize>, Option<usize>)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    for (idx, g) in groups.iter().enumerate() {
        let end = g.insert_at.min(len);
        if end >= from {
            out.push((from..end, Some(idx)));
            from = end;
        }
    }
    if from < len {
        out.push((from..len, None));
    }
    out
}

