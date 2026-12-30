//! Match highlight queries on [`Find`], long-prompt fold expansion, and active-match reveal.

use std::borrow::Cow;
use std::ops::Range;

use opencode_kit::model::Message;
use rune::{TextHighlight, Tx};
use session_view::palette::Pal;
pub use session_view::style::{ACTIVE_KEY, find_hit_key, markdown_mark, markdown_mark_in, text_mark, text_mark_in};

use crate::scan::Answer;
use crate::transcript_index::{Results, RowHit, row_hash};
use crate::{Find, FindHost};

impl Find {
    pub(crate) fn results(&self) -> Option<&Results> {
        match &self.open()?.answer {
            Answer::None | Answer::Waiting { .. } => None,
            Answer::Partial { results, .. } | Answer::Complete { results, .. } => Some(results),
        }
    }

    pub(crate) fn complete_results(&self) -> Option<&Results> {
        match &self.open()?.answer {
            Answer::Complete { results, .. } => Some(results),
            _ => None,
        }
    }

    /// The query the matches are for.
    pub(crate) fn answered(&self) -> Option<&str> {
        match &self.open()?.answer {
            Answer::None => None,
            Answer::Waiting { query } | Answer::Partial { query, .. } | Answer::Complete { query, .. } => Some(query),
        }
    }

    /// The lit match: its row and its place in the row.
    pub(crate) fn lit(&self) -> Option<(&RowHit, usize)> {
        self.results()?.locate(self.active_index())
    }

    /// The lit match's `(row_key, start_byte)` anchor for preserving the active highlight across
    /// query refinements while post-layout geometry confirms visibility.
    pub(crate) fn lit_start(&self) -> Option<(Box<str>, usize)> {
        let (hit, local) = self.lit()?;
        let start = hit.ranges.get(local)?.first()?.start;
        Some((hit.key.clone(), start))
    }

    /// The lit match's place in `row_key`'s row, when it is there.
    fn active_in(&self, row_key: &str) -> Option<usize> {
        self.lit().filter(|(h, _)| &*h.key == row_key).map(|(_, local)| local)
    }

    /// Hash included in `RowSpec::build`'s `rune::memo` key: `0` when Find is closed or `row_key`
    /// has no matches, so non-matching rows never rebuild on keystrokes or stepping.
    pub fn row_version(&self, row_key: &str) -> u64 {
        let Some(hit) = self.results().and_then(|r| r.get(row_key)) else { return 0 };
        match self.active_in(row_key) {
            Some(local) => row_hash(&hit.ranges, Some(local)),
            None => hit.version,
        }
    }

    /// Highlights for a user bubble (`text(shown)`).
    pub fn text_highlights(&self, p: &Pal, row_key: &str) -> Vec<TextHighlight> {
        let Some(row) = self.results().and_then(|r| r.get(row_key)) else { return Vec::new() };
        let active = self.active_in(row_key);
        row.ranges
            .iter()
            .enumerate()
            .filter_map(|(i, rs)| Some(text_mark_in(p, rs.first()?.clone(), row_key, i, active == Some(i))))
            .collect()
    }

    /// Highlights for an assistant `Markdown` block (`Part::Text`).
    pub fn markdown_highlights(&self, p: &Pal, row_key: &str) -> Vec<(&[Range<usize>], rune_kit::Highlight)> {
        let Some(row) = self.results().and_then(|r| r.get(row_key)) else { return Vec::new() };
        let active = self.active_in(row_key);
        row.ranges
            .iter()
            .enumerate()
            .map(|(i, rs)| (rs.as_slice(), markdown_mark_in(p, row_key, i, active == Some(i))))
            .collect()
    }

    /// A row's matches (source byte ranges of its text) and which of them is active, for a
    /// view that paints them itself (`genui`).
    #[allow(clippy::type_complexity)]
    pub fn row_hits(&self, row_key: &str) -> Option<(&[Vec<Range<usize>>], Option<usize>)> {
        let hit = self.results()?.get(row_key)?;
        Some((hit.ranges.as_slice(), self.active_in(row_key)))
    }
}

/// Prepared fold geometry for one currently folded long user prompt, constructed once per row
/// so testing many matches in the same prompt avoids repeated transcript scans and allocations.
pub(crate) struct PreparedFold<'a> {
    body: Cow<'a, str>,
    wrap_w: f32,
    bubble_lh: f32,
    clear: f32,
    markdown: bool,
    wrap_code: bool,
}

impl<'a> PreparedFold<'a> {
    /// Returns `Some` only when `row_key` is a currently folded user prompt (`> OVER` lines and
    /// not expanded), using O(1) `hot_index_of` lookup and the renderer's `wrap_code_blocks`.
    pub(crate) fn for_row(s: &'a dyn FindHost, sid: &str, row_key: &str) -> Option<Self> {
        if !s.fold_user_messages() {
            return None;
        }
        let id = row_key.strip_prefix("u-")?;
        if s.expanded().contains(&session_view::fold::key(id)) {
            return None;
        }
        let t = s.transcript(sid)?;
        let idx = t.hot_index_of(id)?;
        let Message::User { text, .. } = t.messages.get(idx)? else { return None };
        let body = text.as_cow();
        let quotes = !opencode_kit::model::user_comments(id).is_empty() && !body.trim().is_empty();
        let vp = s
            .timeline_view_rect()
            .map_or_else(session_view::fold::viewport_width, |[_, _, w, _]| {
                w.clamp(0.0, session_view::fold::default_viewport())
            });
        let wrap_w = session_view::fold::text_width(vp, quotes);
        let bubble_lh = session_view::style::bubble_font(true).line_px();
        let clear = session_view::fold::SHOW as f32 * bubble_lh - session_view::fold::FADE;
        let markdown = s.user_markdown_enabled() && session_view::user_markdown::has_markdown(&body);
        if markdown {
            let wrap_code = s.wrap_code_blocks();
            let over_limit = (session_view::fold::OVER as f32 + 2.0) * bubble_lh;
            let vis_h = session_view::user_markdown::visual_height_capped(&body, wrap_w, wrap_code, over_limit);
            if (vis_h / bubble_lh.max(1.0)).round() as usize <= session_view::fold::OVER {
                return None;
            }
            Some(Self { body, wrap_w, bubble_lh, clear, markdown: true, wrap_code })
        } else {
            let shown = if session_view::user_markdown::skips_bubble_badges(body.len(), false) {
                body
            } else {
                match body {
                    Cow::Borrowed(b) => s.bubble_text(id, b),
                    Cow::Owned(o) => Cow::Owned(s.bubble_text(id, &o).into_owned()),
                }
            };
            if session_view::fold::plain_lines(&shown, wrap_w) <= session_view::fold::OVER {
                return None;
            }
            Some(Self { body: shown, wrap_w, bubble_lh, clear, markdown: false, wrap_code: false })
        }
    }

    /// Whether `end_byte` falls in or past the 40 pt fading / clipped fold region.
    pub(crate) fn hides(&self, end_byte: usize) -> bool {
        let end = self.body.ceil_char_boundary(end_byte.min(self.body.len()));
        let hit_h = if self.markdown {
            session_view::user_markdown::visual_height_capped(
                &self.body[..end],
                self.wrap_w,
                self.wrap_code,
                self.clear + self.bubble_lh,
            )
        } else {
            let prefix = &self.body[..end];
            let (_, measured_h) = session_view::fold::measure(prefix, self.wrap_w);
            let hard_h = prefix.split('\n').count() as f32 * self.bubble_lh;
            measured_h.max(hard_h)
        };
        hit_h > self.clear
    }
}

/// Whether `end_byte` in `row_key` falls inside the clipped or 40 pt fading region of a currently
/// folded long user prompt (`search-controller.ts`: `rect.bottom > fold.bottom - FOLD_FADE`).
fn is_hidden_in_fold(s: &dyn FindHost, sid: &str, row_key: &str, end_byte: usize) -> bool {
    PreparedFold::for_row(s, sid, row_key).is_some_and(|fold| fold.hides(end_byte))
}

/// Opens a folded long user prompt when the lit match falls in or past its 40 pt fading
/// region (`search-controller.ts`: `rect.bottom > fold.bottom - FOLD_FADE`).
pub fn unfold_if_hidden(s: &mut dyn FindHost, sid: &str, row_key: &str, end_byte: usize) -> bool {
    if !is_hidden_in_fold(s, sid, row_key, end_byte) {
        return false;
    }
    let Some(id) = row_key.strip_prefix("u-") else { return false };
    s.expanded_mut().insert(session_view::fold::key(id));
    true
}

/// Scrolls the timeline to bring the lit match into view, unfolding its user bubble if needed.
pub fn seek_active(s: &mut dyn FindHost, tx: &mut Tx) {
    let Some(sid) = s.active_session_id().map(str::to_owned) else { return };
    let Some((row_key, end_byte)) = s
        .find()
        .lit()
        .map(|(h, local)| (h.key.to_string(), h.ranges[local].last().map_or(0, |r| r.end)))
    else {
        return;
    };
    if unfold_if_hidden(s, &sid, &row_key, end_byte) {
        tx.instant();
    }
    let scroll_key = format!("scroll-{sid}");
    // Mount the match's row, then land the match where Desktop's `probeSeek` puts it
    // (`search-controller.ts:305-308`, scrolled with `behavior: "auto"`): centred in the full
    // scroll viewport down to the page foot. Official places `[data-session-title]` outside
    // `<ScrollView>` (`virtualizer.tsx:1182-1190`), so `root.querySelector("[data-session-title]")`
    // returns null (`inset = 0`).
    tx.scroll_center_in_instant(&scroll_key, &row_key);
    if let (Some([_, top, _, _]), Some([_, page_y, _, page_h])) = (s.timeline_view_rect(), s.timeline_page_rect()) {
        // Official `search-controller.ts:303-308` places the active text range's vertical midpoint
        // (`Range::getBoundingClientRect()`) at the centre of the full scroll viewport
        // (`page_y + page_h - top`, running behind the composer with `inset = 0`), and Chromium
        // snaps `scrollTo({ top })` to whole device pixels (`round(top * dpr) / dpr`).
        tx.scroll_key_center_at(ACTIVE_KEY, (page_y + page_h - top) * 0.5);
    } else {
        tx.scroll_center_in_instant(&scroll_key, ACTIVE_KEY);
    }
    let count = s.find().count();
    if count > 0 && tx.system_screen_reader() {
        tx.announce(opencode_i18n::t!("rune.a11y.find.match", at = s.find().active_index() + 1, count = count), rune::LiveRegion::Polite);
    }
}
