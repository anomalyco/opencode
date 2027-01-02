//! Turn-level media aggregation and tool-result image deduplication/sizing
//! (`packages/session-ui/src/media/turn-media.ts`, `tool-images.ts`, `opencode#68464`).

use std::collections::HashMap;
use std::ops::Range;

use opencode_kit::model::{Attachment, Message, Part, Transcript};

use crate::detail::{self, Detail, Placement as DetailPlacement};
use crate::media::knobs::{Config, Dedupe};
use crate::media::parse::{media_mention_folders, media_mentions, same_media_file};

/// The row that owns a gallery. Only the overflow button retains a copy of the ID.
#[derive(Clone, Copy)]
pub(crate) enum Origin<T> {
    Reply(Option<T>),
    Turn(T),
    Tool(T),
}

impl Origin<&str> {
    pub(super) fn owned(self) -> Origin<String> {
        match self {
            Self::Reply(id) => Origin::Reply(id.map(str::to_owned)),
            Self::Turn(id) => Origin::Turn(id.to_owned()),
            Self::Tool(id) => Origin::Tool(id.to_owned()),
        }
    }
}

impl Origin<String> {
    // Resolve on press: the steps belonging to a running turn can change between paints.
    pub(super) fn messages(&self, t: &Transcript) -> Option<Vec<String>> {
        let index = match self {
            Self::Reply(Some(id)) | Self::Turn(id) => t.messages.iter().position(|m| m.id() == id)?,
            Self::Tool(id) => crate::tools::media::call_index(t, id)?,
            Self::Reply(None) => return None,
        };
        let anchor = matches!(t.messages[index], Message::User { .. } | Message::Note { .. });
        let range = turn_range_impl(t, index + usize::from(anchor));
        let start = range.start.saturating_sub(1);
        Some(t.messages[start..range.end].iter().map(|m| m.id().to_owned()).collect())
    }
}

/// The media a finished turn named, for its gallery above the footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnMediaFiles {
    pub id: String,
    pub paths: Vec<String>,
    pub folders: HashMap<String, String>,
}

/// Finds the assistant message slice belonging to the turn that contains message index `idx`.
#[inline]
pub fn turn_range(t: &Transcript, idx: usize) -> Range<usize> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { turn_range_impl(t, idx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::turn_range(t, idx) }
}

pub(super) fn turn_range_impl(t: &Transcript, idx: usize) -> Range<usize> {
    if idx >= t.messages.len() {
        return 0..0;
    }
    let prompt = t.messages[..idx]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }));
    let from = prompt.map_or(0, |i| i + 1);
    let end = t.messages[idx..]
        .iter()
        .position(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .map_or(t.messages.len(), |n| idx + n);
    from..end
}

/// Stable turn identifier (the user prompt message id, or first assistant message id).
#[inline]
pub fn turn_id(t: &Transcript, idx: usize) -> &str {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { turn_id_impl(t, idx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::turn_id(t, idx) }
}

pub(super) fn turn_id_impl(t: &Transcript, idx: usize) -> &str {
    if idx >= t.messages.len() {
        return "";
    }
    t.messages[..=idx]
        .iter()
        .rev()
        .find(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .or_else(|| t.messages.get(idx))
        .map_or("", Message::id)
}

fn assistant_texts(messages: &[Message]) -> impl Iterator<Item = &opencode_kit::model::ProseText> {
    messages.iter().flat_map(|m| match m {
        Message::Assistant(a) => &*a.parts,
        _ => &[],
    })
    .filter_map(|part| match part {
        Part::Text { text } if text.may_have_inline_media() => Some(text),
        _ => None,
    })
}

/// The media files a turn's replies name in inline code, each once, in order, excluding those
/// already named in `shown` or `skip`.
#[inline]
pub fn turn_media(messages: &[Message], shown: &str, skip: &[String]) -> Vec<String> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { turn_media_impl(messages, shown, skip) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::turn_media(messages, shown, skip) }
}

pub(super) fn turn_media_impl(messages: &[Message], shown: &str, skip: &[String]) -> Vec<String> {
    let mut hidden: Vec<String> = media_mentions(shown);
    hidden.extend(skip.iter().cloned());

    let mut out: Vec<String> = Vec::new();
    for text in assistant_texts(messages) {
        for path in text.with_str(media_mentions) {
            if hidden.iter().any(|other| same_media_file(other, &path)) {
                continue;
            }
            if out.iter().any(|other| same_media_file(other, &path)) {
                continue;
            }
            out.push(path);
        }
    }
    out
}

/// Where each relative file named by a turn's replies is looked for first: in the folder its
/// first naming reply mentioned before it.
pub fn turn_media_folders(messages: &[Message]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for text in assistant_texts(messages) {
        for (file, folder_path) in text.with_str(media_mention_folders) {
            out.entry(file).or_insert(folder_path);
        }
    }
    out
}

/// Whether tool call `t` has a visible row under timeline detail `detail`.
fn tool_shows(t: &opencode_kit::model::ToolPart, detail: Detail) -> bool {
    let cat = detail::tool_category(&t.name);
    detail.placement(cat) != DetailPlacement::Hidden
        || detail::failed_summary(&t.name, &t.status, t.payload.summary())
}

/// The named images returned by visible tool calls in `messages`.
#[inline]
pub fn turn_tool_media(messages: &[Message], detail: Detail) -> Vec<String> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { turn_tool_media_impl(messages, detail) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::turn_tool_media(messages, detail) }
}

pub(super) fn turn_tool_media_impl(messages: &[Message], detail: Detail) -> Vec<String> {
    let mut out = Vec::new();
    for m in messages {
        let step = match m {
            Message::Assistant(a) => Some(a),
            Message::Note { step, .. } => Some(&**step),
            _ => None,
        };
        let Some(a) = step else { continue };
        for part in &a.parts {
            if let Part::Tool(t) = part
                && tool_shows(t, detail)
            {
                for f in crate::images::shown_tool_files(&t.name, &t.payload, t.files()).iter() {
                    if f.is_image() && !f.name.is_empty() {
                        out.push(f.name.clone());
                    }
                }
                out.extend(crate::tools::media::saved_tool_paths(t));
            }
        }
    }
    out
}

/// What a finished turn's gallery gathers: files named by the turn's replies that aren't already
/// shown by the last reply or by visible tool calls (as `cfg.dedupe` decides).
pub fn turn_gallery_media(
    id: &str,
    messages: &[Message],
    last_text: &str,
    cfg: &Config,
    detail: Detail,
) -> Option<TurnMediaFiles> {
    gallery_for_turn(id, messages, last_text, cfg, detail, None)
}

#[inline]
pub(crate) fn gallery_for_turn(
    id: &str,
    messages: &[Message],
    last_text: &str,
    cfg: &Config,
    detail: Detail,
    index: Option<&super::index::ReplyIndex>,
) -> Option<TurnMediaFiles> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { gallery_for_turn_impl(id, messages, last_text, cfg, detail, index) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::gallery_for_turn(id, messages, last_text, cfg, detail, index) }
}

pub(super) fn gallery_for_turn_impl(
    id: &str,
    messages: &[Message],
    last_text: &str,
    cfg: &Config,
    detail: Detail,
    index: Option<&super::index::ReplyIndex>,
) -> Option<TurnMediaFiles> {
    if !cfg.enabled || !cfg.turn {
        return None;
    }
    let shown = if cfg.dedupe == Dedupe::Off { "" } else { last_text };
    let skip = if cfg.dedupe == Dedupe::Tools {
        turn_tool_media_impl(messages, detail)
    } else {
        Vec::new()
    };
    if let Some(index) = index {
        let mut paths: Vec<String> = Vec::new();
        for message in messages {
            for row in index.message(message.id()) {
                if !shown.is_empty() && row.occurs_in(shown)
                    || skip.iter().any(|p| same_media_file(p, &row.path))
                    || paths.iter().any(|p| p == row.path.as_ref())
                {
                    continue;
                }
                paths.push(row.path.to_string());
            }
        }
        return (!paths.is_empty()).then(|| TurnMediaFiles {
            id: id.to_owned(), paths, folders: HashMap::new(),
        });
    }
    let paths = turn_media_impl(messages, shown, &skip);
    if paths.is_empty() {
        return None;
    }
    Some(TurnMediaFiles {
        id: id.to_owned(),
        paths,
        folders: turn_media_folders(messages),
    })
}

/// Tool call images without those already claimed by a reply of the turn (`named`).
pub fn shown_tool_images<'a>(images: &'a [Attachment], named: &[String]) -> Vec<&'a Attachment> {
    if named.is_empty() {
        return images.iter().collect();
    }
    images
        .iter()
        .filter(|img| img.name.is_empty() || !named.iter().any(|file| same_media_file(file, &img.name)))
        .collect()
}

fn hash_media_stamp<S: crate::TimelineHost, T: std::hash::Hash>(
    s: &S,
    session: &str,
    media_cfg: u64,
    extra: T,
) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let m = s.media_store();
    let mut h = DefaultHasher::new();
    (
        media_cfg,
        m.markdown.version(),
        m.videos.version(),
        m.audio.version(),
        m.media_ui.version(),
        m.viewing.as_ref().map(|v| v.id.as_str()),
        s.session_directory(session),
        s.reply_media_version(session),
        extra,
    )
        .hash(&mut h);
    h.finish()
}

/// Memo stamp for reply-inline media galleries on `RowContent::TurnText`.
#[inline]
pub(crate) fn text_media_stamp<S: crate::TimelineHost>(
    s: &S,
    t: &Transcript,
    message: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { text_media_stamp_impl(s, t, message, media_cfg, detail) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::text_media_stamp(s, t, message, media_cfg, detail) }
}

pub(super) fn text_media_stamp_impl<S: crate::TimelineHost>(
    s: &S,
    t: &Transcript,
    message: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    let cfg = Config::read(true, s.knobs());
    let skip_len = if cfg.dedupe == Dedupe::Tools {
        turn_tool_media_impl(&t.messages[turn_range_impl(t, message)], detail).len()
    } else {
        0
    };
    hash_media_stamp(s, &t.session, media_cfg, skip_len)
}

/// Memo stamp for turn-end media galleries on `RowContent::TurnFooter` / `TurnTail`.
#[inline]
pub(crate) fn turn_media_stamp<S: crate::TimelineHost>(
    s: &S,
    t: &Transcript,
    idx: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { turn_media_stamp_impl(s, t, idx, media_cfg, detail) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::turn_media_stamp(s, t, idx, media_cfg, detail) }
}

pub(super) fn turn_media_stamp_impl<S: crate::TimelineHost>(
    s: &S,
    t: &Transcript,
    idx: usize,
    media_cfg: u64,
    detail: Detail,
) -> u64 {
    let last_text = crate::timeline::parts::last_reply_text(&t.messages[idx]).filter(|p| p.may_have_inline_media() || s.reply_index(&t.session).is_some()).map_or(std::borrow::Cow::Borrowed(""), opencode_kit::model::ProseText::as_cow);
    let cfg = Config::read(true, s.knobs());
    let paths = gallery_for_turn_impl(turn_id_impl(t, idx), &t.messages[turn_range_impl(t, idx)], &last_text, &cfg, detail, s.reply_index(&t.session))
        .map(|g| g.paths);
    hash_media_stamp(s, &t.session, media_cfg, paths)
}

/// Memo stamp for tool-image deduplication on `TurnRowKind::Calls`.
#[inline]
pub(crate) fn tool_media_stamp(t: &Transcript, start: usize, media_cfg: u64) -> u64 {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { tool_media_stamp_impl(t, start, media_cfg) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::split_bridge::tool_media_stamp(t, start, media_cfg) }
}

pub(super) fn tool_media_stamp_impl(t: &Transcript, start: usize, media_cfg: u64) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let named = turn_media_impl(&t.messages[turn_range_impl(t, start)], "", &[]);
    let mut h = DefaultHasher::new();
    (media_cfg, named).hash(&mut h);
    h.finish()
}

