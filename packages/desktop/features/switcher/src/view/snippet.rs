//! A palette row's line of context: which full text row a session shows, and how the line draws.

use opencode_i18n::t;
use opencode_search::fulltext::{Kind as FullTextKind, Snippet};
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use rune::{Direction, El, Span, row, text};

use super::META;
use crate::FullTextRow;
use crate::entries::{Action, Entry};

/// A session only its messages matched: its title's line, and under it the line of context, each
/// 16 tall and 2 apart, with 7 above and below.
pub(super) const SNIPPET_H: f32 = SNIPPET_PAD + LINE_H + SNIPPET_GAP + LINE_H + SNIPPET_PAD;
pub(super) const SNIPPET_PAD: f32 = 7.0;
pub(super) const SNIPPET_GAP: f32 = 2.0;
pub(super) const LINE_H: f32 = 16.0;
/// Precomputed query folding for [`snippet`], constructed once per dialog or section pass
/// (`None` when full-text is empty or the query is blank).
pub(super) struct SnippetQuery {
    fold: opencode_search::SearchFold,
    folded: String,
}

impl SnippetQuery {
    pub(super) fn new(q: &str, fulltext: &[FullTextRow]) -> Option<Self> {
        let trimmed = q.trim();
        if fulltext.is_empty() || trimmed.is_empty() {
            return None;
        }
        let fold = opencode_search::SearchFold::for_query(trimmed);
        let folded = fold.fold(trimmed);
        Some(Self { fold, folded })
    }
}

/// The full text row a session's palette row shows under its title: when its messages matched
/// and its title doesn't hold the query.
pub(super) fn snippet<'a>(e: &Entry, sq: Option<&SnippetQuery>, fulltext: &'a [FullTextRow]) -> Option<&'a FullTextRow> {
    let sq = sq?;
    let Action::Session(id) = &e.action else { return None };
    let found = fulltext.iter().find(|r| r.session == *id)?;
    (!sq.fold.fold(&e.title).contains(&sq.folded)).then_some(found)
}

/// A full text row's line of context (`UI_SMALL`, `text-faint`): what matched in the accent, an
/// ellipsis where it was cut, "Draft" before a draft's, and the session's other matches as "+n"
/// at its end, in the age's figures. Too long, it fades out before the "+n".
pub fn snippet_line(p: &Pal, r: &FullTextRow) -> El {
    snippet_line_parts(p, r.kind, &r.snippet, r.more)
}

/// Renders a full-text snippet line from its individual parts so external surfaces (such as
/// Home search) can draw snippets without converting row wrappers.
pub fn snippet_line_parts(p: &Pal, kind: FullTextKind, snippet: &Snippet, more: usize) -> El {
    let (body, spans) = context_text(snippet);
    let spans: Vec<Span> = spans.into_iter().map(|(start, end)| Span::new(start, end).color(p.accent)).collect();
    let mut line = row().key("snippet").w_full().min_w(0.0).h(LINE_H).gap(6.0).center_y();
    if kind == FullTextKind::Draft {
        line = line.child(text(t!("rune.search.draft")).key("kind").font(UI_SMALL).color(p.muted));
    }
    line = line.child(text(body).key("context").font(UI_SMALL).color(p.faint).spans(spans).truncate_fade().grow(1.0).shrink().min_w(0.0).dir(Direction::Auto));
    if more > 0 {
        line = line.child(text(format!("+{more}")).key("more").ml(2.0).font(META).color(p.muted));
    }
    line
}

/// A snippet's words with one ellipsis at each end it was cut (dots of its own there give way to
/// it), and its marks' byte ranges in them.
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
