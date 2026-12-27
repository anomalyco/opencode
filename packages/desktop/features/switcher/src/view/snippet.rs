//! A palette row's line of context: which full text row a session shows, and how the line draws.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
use opencode_search::fulltext::{Kind as FullTextKind, Snippet};
use opencode_ui::palette::Pal;
#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::style::UI_SMALL;
use rune::El;
#[cfg(not(target_arch = "wasm32"))]
use rune::{ColorSpan, Direction, row, text};

#[cfg(not(target_arch = "wasm32"))]
use super::META;
use crate::FullTextRow;
use crate::entries::Entry;
#[cfg(not(target_arch = "wasm32"))]
use crate::entries::{Action, contains_fold};

/// A session only its messages matched: its title's line, and under it the line of context, each
/// 16 tall and 2 apart, with 7 above and below.
pub(super) const SNIPPET_H: f32 = SNIPPET_PAD + LINE_H + SNIPPET_GAP + LINE_H + SNIPPET_PAD;
pub(super) const SNIPPET_PAD: f32 = 7.0;
pub(super) const SNIPPET_GAP: f32 = 2.0;
pub(super) const LINE_H: f32 = 16.0;
/// Precomputed query folding and session index for [`snippet`], constructed once per dialog or
/// section pass (`None` when full-text is empty or the query is blank).
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct SnippetQuery<'a> {
    fold: opencode_search::SearchFold,
    folded: String,
    by_session: HashMap<&'a str, usize>,
}

/// Zero-sized placeholder on `wasm32`, where local full-text rows are always empty.
#[cfg(target_arch = "wasm32")]
pub(super) struct SnippetQuery<'a>(PhantomData<&'a ()>);

#[cfg(not(target_arch = "wasm32"))]
impl<'a> SnippetQuery<'a> {
    pub(super) fn new(q: &str, fulltext: &'a [FullTextRow]) -> Option<Self> {
        let trimmed = q.trim();
        if fulltext.is_empty() || trimmed.is_empty() {
            return None;
        }
        let fold = opencode_search::SearchFold::for_query(trimmed);
        let folded = fold.fold(trimmed);
        let mut by_session = HashMap::with_capacity(fulltext.len());
        for (idx, item) in fulltext.iter().enumerate() {
            // Preserve `Iterator::find`'s first-match semantics on duplicate session IDs.
            by_session.entry(item.session.as_str()).or_insert(idx);
        }
        Some(Self { fold, folded, by_session })
    }

    fn title_contains(&self, title: &str) -> bool {
        if self.folded.is_empty() {
            return true;
        }
        if title.is_ascii() {
            // `SearchFold::fold` reduces ASCII input to `to_ascii_lowercase()` regardless of flags,
            // so a non-ASCII folded needle can never match and an ASCII needle needs no allocation.
            return self.folded.is_ascii() && contains_fold(title, &self.folded);
        }
        self.fold.fold(title).contains(&self.folded)
    }
}

#[cfg(target_arch = "wasm32")]
impl<'a> SnippetQuery<'a> {
    pub(super) fn new(_q: &str, _fulltext: &'a [FullTextRow]) -> Option<Self> {
        None
    }
}

/// The full text row a session's palette row shows under its title: when its messages matched
/// and its title doesn't hold the query.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn snippet<'a>(e: &Entry, sq: Option<&SnippetQuery<'_>>, fulltext: &'a [FullTextRow]) -> Option<&'a FullTextRow> {
    let sq = sq?;
    let Action::Session(id) = &e.action else { return None };
    let &idx = sq.by_session.get(id.as_str())?;
    let found = fulltext.get(idx).filter(|r| r.session == *id)?;
    (!sq.title_contains(&e.title)).then_some(found)
}

/// Always `None` on `wasm32`, where local full-text rows are always empty.
#[cfg(target_arch = "wasm32")]
pub(super) fn snippet<'a>(_e: &Entry, _sq: Option<&SnippetQuery<'_>>, _fulltext: &'a [FullTextRow]) -> Option<&'a FullTextRow> {
    None
}

/// A full text row's line of context (`UI_SMALL`, `text-faint`): what matched in the accent, an
/// ellipsis where it was cut, "Draft" before a draft's, and the session's other matches as "+n"
/// at its end, in the age's figures. Too long, it fades out before the "+n".
pub fn snippet_line(p: &Pal, r: &FullTextRow) -> El {
    snippet_line_parts(p, r.kind, &r.snippet, r.more)
}

/// Renders a full-text snippet line from its individual parts so external surfaces (such as
/// Home search) can draw snippets without converting row wrappers.
#[cfg(not(target_arch = "wasm32"))]
pub fn snippet_line_parts(p: &Pal, kind: FullTextKind, snippet: &Snippet, more: usize) -> El {
    let (body, spans) = context_text(snippet);
    let spans: Vec<ColorSpan> = spans
        .into_iter()
        .filter_map(|(start, end)| Some(ColorSpan::new(u32::try_from(start).ok()?, u32::try_from(end).ok()?, p.accent)))
        .collect();
    let mut line = row().key("snippet").w_full().min_w(0.0).h(LINE_H).gap(6.0).center_y();
    if kind == FullTextKind::Draft {
        line = line.child(text(t!("rune.search.draft")).key("kind").font(UI_SMALL).color(p.muted));
    }
    let context = text(body).key("context").font(UI_SMALL).color(p.faint);
    let context = if spans.is_empty() { context } else { context.color_spans_shared(Rc::from(spans)) };
    line = line.child(context.truncate_fade().grow(1.0).shrink().min_w(0.0).dir(Direction::Auto));
    if more > 0 {
        line = line.child(rune::el::text_fmt(format_args!("+{more}")).key("more").ml(2.0).font(META).color(p.muted));
    }
    line
}

/// Empty placeholder on `wasm32`, where local full-text rows are always empty.
#[cfg(target_arch = "wasm32")]
pub fn snippet_line_parts(_p: &Pal, _kind: FullTextKind, _snippet: &Snippet, _more: usize) -> El {
    rune::el()
}

/// A snippet's words with one ellipsis at each end it was cut (dots of its own there give way to
/// it), and its marks' byte ranges in them.
#[cfg(not(target_arch = "wasm32"))]
fn context_text(snippet: &Snippet) -> (String, Vec<(usize, usize)>) {
    let dots = ['.', '\u{2026}', ' '];
    let mut words = snippet.text.as_str();
    if snippet.cut_after {
        words = words.trim_end_matches(dots);
    }
    let skip = if snippet.cut_before { words.len() - words.trim_start_matches(dots).len() } else { 0 };
    let words = &words[skip..];
    let lead = if snippet.cut_before { "\u{2026}" } else { "" };
    let tail = if snippet.cut_after { "\u{2026}" } else { "" };
    let marks = snippet
        .marks
        .iter()
        .filter_map(|m| {
            let (start, end) = (m.start.max(skip) - skip, m.end.min(skip + words.len()).saturating_sub(skip));
            (start < end).then(|| (start + lead.len(), end + lead.len()))
        })
        .collect();
    (format!("{lead}{words}{tail}"), marks)
}
